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

//! # Multi-Block Migration v6
//!
//! Adds the reference of the pallet to the account of every contract.
//!
//! From storage version 6 on, the pallet references the account of every contract, and the account
//! of every pre-compile with a contract info, for [`ReferenceReason::Contract`], from its creation
//! until its deletion. This provides for the account. Before, the existential deposit (ED) on the
//! account did.
//!
//! v6 walks `AccountInfoOf`. For every row of type contract, which includes the contract info of a
//! pre-compile, it adds the reference. This does nothing if the reference is already there, as on a
//! chain where the account got the names of its references before, see [`frame_system::naming`].
//! Rows of plain and EIP-7702 delegated EOAs are left alone: the pallet does not reference their
//! accounts.
//!
//! v6 moves no balance. The ED stays on every account, and v6 changes neither the total nor the
//! active issuance. The balance a contract sees does not change either: it leaves the ED out
//! whatever provides for the account. The `try-runtime` checks do not compare balances or the
//! issuance: other pallets can change both in the blocks v6 runs in.
//!
//! Every iteration of a step visits one row and is charged its own benchmarked weight. The cursor
//! is the address of the last row visited. The migration fails on a value that does not decode
//! in the layout of storage version 5, and the step that fails is rolled back as a whole.
//!
//! A failed step rolls back only itself: the rows converted in earlier steps keep the references
//! v6 added.
//!
//! v6 relies on the pallet refusing calls and instantiations while multi-block migrations run: no
//! contract is created in the layout of version 6 before v6 has completed.
//!
//! v6 declares the storage item it reads and its value types itself. It maps an address to its
//! account with [`crate::Config::AddressMapper`], which is live code: `AccountId32Mapper` reads
//! `OriginalAccount`.

use super::{UncheckedSteppedMigration, VersionedSteppedMigration};
use crate::{AddressMapper, Config, LOG_TARGET, ReferenceReason, weights::WeightInfo};
use core::marker::PhantomData;
use frame_support::{migrations::SteppedMigrationError, weights::WeightMeter};
use layout::{AccountInfoOf, AccountType};
use sp_core::H160;

#[cfg(feature = "try-runtime")]
use alloc::vec::Vec;
#[cfg(feature = "try-runtime")]
use checks::State;
#[cfg(feature = "try-runtime")]
use codec::{DecodeAll, Encode};

extern crate alloc;

/// Adds the provider reference of the pallet to every contract account, and its consumer
/// reference where the account has none, at on-chain storage version 5.
pub type Migration<T> = VersionedSteppedMigration<5, 6, Unchecked<T>, T>;

/// The logic of [`Migration`], without the storage version check and write.
pub struct Unchecked<T>(PhantomData<T>);

impl<T: Config> UncheckedSteppedMigration for Unchecked<T> {
	/// The address of the last `AccountInfoOf` row visited.
	type Cursor = H160;

	fn step(
		mut cursor: Option<Self::Cursor>,
		meter: &mut WeightMeter,
	) -> Result<Option<Self::Cursor>, SteppedMigrationError> {
		let required = <T as Config>::WeightInfo::v6_account_info_step();
		if !meter.can_consume(required) {
			return Err(SteppedMigrationError::InsufficientWeight { required });
		}

		loop {
			if meter.try_consume(required).is_err() {
				break;
			}
			cursor = Self::step_once(cursor)?;
			if cursor.is_none() {
				break;
			}
		}
		Ok(cursor)
	}

	/// Records every contract account with its references and its dust. Fails on a row the
	/// migration would fail on.
	#[cfg(feature = "try-runtime")]
	fn pre_upgrade() -> Result<Vec<u8>, sp_runtime::TryRuntimeError> {
		let state = State::read::<T>()?;
		log::info!(
			target: LOG_TARGET,
			"v6: {} contract accounts to convert, {} of them pre-compiles",
			state.accounts.len(),
			state.precompiles,
		);
		Ok(state.encode())
	}

	/// Checks that no contract account was added or removed, and that every recorded account has
	/// the same dust and is referenced as a contract. Balances, the issuance and other references
	/// are not checked: in the blocks between `pre_upgrade` and
	/// `post_upgrade` other pallets can change them.
	#[cfg(feature = "try-runtime")]
	fn post_upgrade(state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		let before = State::decode_all(&mut &state[..])
			.map_err(|_| "v6: pre_upgrade state does not decode")?;
		let after = State::read::<T>()?;
		before.check(&after)?;
		log::info!(target: LOG_TARGET, "v6: converted {} contract accounts", after.accounts.len());
		Ok(())
	}
}

impl<T: Config> Unchecked<T> {
	/// Visit the next `AccountInfoOf` row after `last`, returning its address, or `None` once no
	/// row is left.
	///
	/// A row of type contract gets a [`ReferenceReason::Contract`] on its account. Fails, writing
	/// nothing, if the value of the row does not decode.
	pub fn step_once(last: Option<H160>) -> Result<Option<H160>, SteppedMigrationError> {
		let mut addresses = match last {
			Some(last) => AccountInfoOf::<T>::iter_keys_from_key(last),
			None => AccountInfoOf::<T>::iter_keys(),
		};
		let Some(address) = addresses.next() else {
			return Ok(None);
		};
		let info = AccountInfoOf::<T>::try_get(address).map_err(|()| {
			log::error!(target: LOG_TARGET, "v6: AccountInfoOf[{address:?}] does not decode");
			SteppedMigrationError::Failed
		})?;
		if let AccountType::Contract(_) = info.account_type {
			let account = T::AddressMapper::to_account_id(&address);
			frame_system::Pallet::<T>::add_reference(&account, ReferenceReason::Contract).map_err(
				|err| {
					log::error!(target: LOG_TARGET, "v6: no reference on {address:?}: {err:?}");
					SteppedMigrationError::Failed
				},
			)?;
		}
		Ok(Some(address))
	}
}

#[cfg(any(feature = "runtime-benchmarks", test))]
impl<T: Config> Unchecked<T> {
	/// Remove every `AccountInfoOf` row. Benchmark helper.
	#[cfg(feature = "runtime-benchmarks")]
	pub fn clear() {
		let _ = AccountInfoOf::<T>::clear(u32::MAX, None);
	}

	/// Store a contract row for `address` in the layout of storage version 5, with a trie id of
	/// the largest length. Its account is left as it is. Test/benchmark helper.
	pub fn insert_contract_before(address: H160) {
		let byte = address.0[0];
		let contract_info = layout::ContractInfo::<T> {
			trie_id: frame_support::BoundedVec::truncate_from(alloc::vec![byte; 128]),
			code_hash: sp_core::H256::repeat_byte(byte),
			storage_bytes: 0,
			storage_items: 0,
			storage_byte_deposit: Default::default(),
			storage_item_deposit: Default::default(),
			storage_base_deposit: Default::default(),
			immutable_data_len: 0,
		};
		AccountInfoOf::<T>::insert(
			address,
			layout::AccountInfo { account_type: AccountType::Contract(contract_info), dust: 0 },
		);
	}
}

/// The storage item v6 reads and the layout of its value at storage version 5.
mod layout {
	use crate::{BalanceOf, Config, Pallet};
	use codec::{Decode, Encode};
	use frame_support::{Blake2_128Concat, BoundedVec, pallet_prelude::ConstU32, storage_alias};
	use sp_core::{H160, H256};

	/// The data of a contract or an EOA, by address.
	#[storage_alias]
	pub type AccountInfoOf<T: Config> =
		StorageMap<Pallet<T>, Blake2_128Concat, H160, AccountInfo<T>>;

	/// The value of [`AccountInfoOf`].
	#[derive(Encode, Decode)]
	pub struct AccountInfo<T: Config> {
		pub account_type: AccountType<T>,
		pub dust: u32,
	}

	/// The kind of account a row of [`AccountInfoOf`] describes.
	#[derive(Encode, Decode)]
	pub enum AccountType<T: Config> {
		/// A contract, or a pre-compile with a contract info.
		Contract(ContractInfo<T>),
		/// An EOA without delegation.
		EOA,
		/// An EOA delegated with EIP-7702.
		DelegatedEOA {
			delegate_target: Option<H160>,
			contract_info: ContractInfo<T>,
			payer: Option<T::AccountId>,
		},
	}

	/// The contract info of a contract, a pre-compile or a delegated EOA.
	///
	/// The contract info of a pre-compile has the zero code hash, the one of a contract the hash
	/// of its code.
	#[derive(Encode, Decode)]
	pub struct ContractInfo<T: Config> {
		pub trie_id: BoundedVec<u8, ConstU32<128>>,
		pub code_hash: H256,
		pub storage_bytes: u32,
		pub storage_items: u32,
		pub storage_byte_deposit: BalanceOf<T>,
		pub storage_item_deposit: BalanceOf<T>,
		pub storage_base_deposit: BalanceOf<T>,
		pub immutable_data_len: u32,
	}
}

/// The state the `try-runtime` checks of v6 compare.
#[cfg(feature = "try-runtime")]
mod checks {
	use super::layout::{AccountInfoOf, AccountType};
	use crate::{AddressMapper, Config, LOG_TARGET, ReferenceReason};
	use alloc::vec::Vec;
	use codec::{Decode, Encode};
	use sp_core::H160;
	use sp_runtime::TryRuntimeError;

	/// A contract account as the checks see it.
	#[derive(Encode, Decode)]
	pub struct Account {
		pub address: H160,
		pub referenced: bool,
		pub dust: u32,
	}

	/// Every contract account.
	#[derive(Encode, Decode)]
	pub struct State {
		pub accounts: Vec<Account>,
		pub precompiles: u32,
	}

	impl State {
		/// Read the state. Fails on a row of `AccountInfoOf` that does not decode.
		pub fn read<T: Config>() -> Result<Self, TryRuntimeError> {
			let mut accounts = Vec::new();
			let mut precompiles = 0u32;
			for address in AccountInfoOf::<T>::iter_keys() {
				let info = AccountInfoOf::<T>::try_get(address).map_err(|()| {
					log::error!(target: LOG_TARGET, "v6: AccountInfoOf[{address:?}] does not decode");
					"v6: a row of AccountInfoOf does not decode"
				})?;
				let AccountType::Contract(contract_info) = info.account_type else {
					continue;
				};
				if contract_info.code_hash.is_zero() {
					precompiles = precompiles.saturating_add(1);
				}
				let account = T::AddressMapper::to_account_id(&address);
				accounts.push(Account {
					address,
					referenced: frame_system::Pallet::<T>::has_reference(
						&account,
						ReferenceReason::Contract,
					),
					dust: info.dust,
				});
			}
			Ok(Self { accounts, precompiles })
		}

		/// Check `after`, read after the migration, against `self`, read before it.
		///
		/// Passes if the same contract accounts are listed, each with the same dust and with the
		/// reference of the pallet.
		///
		/// On a live chain `pre_upgrade` and `post_upgrade` are blocks apart, and those blocks run
		/// the hooks of other pallets and process messages. These can mint and burn, transfer to a
		/// contract account, and add or remove references of other pallets on it, so the balances,
		/// the issuance and other references are not checked. They cannot run a contract
		/// while the migration runs, so the rows of `AccountInfoOf`, and the dust in them, stay as
		/// they are. Only the pallet removes the reference v6 adds.
		pub fn check(&self, after: &Self) -> Result<(), TryRuntimeError> {
			if self.accounts.len() != after.accounts.len() {
				log::error!(
					target: LOG_TARGET,
					"v6: {} contract accounts before, {} after",
					self.accounts.len(),
					after.accounts.len(),
				);
				return Err("v6: the number of contract accounts changed".into());
			}
			for (before, after) in self.accounts.iter().zip(&after.accounts) {
				if after.address != before.address || after.dust != before.dust || !after.referenced
				{
					log::error!(
						target: LOG_TARGET,
						"v6: contract account {:?} has dust {} and is referenced: {}; \
						 expected {:?} with dust {}, referenced",
						after.address,
						after.dust,
						after.referenced,
						before.address,
						before.dust,
					);
					return Err("v6: a contract account is not converted as expected".into());
				}
			}
			Ok(())
		}
	}
}

#[cfg(test)]
mod tests;
