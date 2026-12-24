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

//! Tests with a second instance that stores its balances by itself.

use crate as pallet_balances;
use crate::ReferenceReason;
use frame_support::{
	assert_ok, derive_impl,
	instances::Instance1,
	parameter_types,
	traits::{Currency, ExistenceRequirement::AllowDeath, StorageMapShim},
};
use sp_runtime::BuildStorage;

type Block = frame_system::mocking::MockBlock<Test>;

frame_support::construct_runtime!(
	pub enum Test {
		System: frame_system,
		Native: pallet_balances,
		Other: pallet_balances::<Instance1>,
	}
);

parameter_types! {
	pub const ExistentialDeposit: u64 = 10;
}

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = Block;
	type AccountData = pallet_balances::AccountData<u64>;
	type OnAccountDataDropped = Native;
}

#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config for Test {
	type AccountStore = System;
	type ExistentialDeposit = ExistentialDeposit;
}

#[derive_impl(pallet_balances::config_preludes::TestDefaultConfig)]
impl pallet_balances::Config<Instance1> for Test {
	type AccountStore = StorageMapShim<
		pallet_balances::Account<Test, Instance1>,
		u64,
		pallet_balances::AccountData<u64>,
	>;
	type ExistentialDeposit = ExistentialDeposit;
}

fn new_test_ext() -> sp_io::TestExternalities {
	frame_system::GenesisConfig::<Test>::default().build_storage().unwrap().into()
}

#[test]
fn instances_have_their_own_references() {
	new_test_ext().execute_with(|| {
		let _ = Native::deposit_creating(&1, 100);
		assert!(System::has_reference(&1, ReferenceReason::<()>::ExistentialDeposit));
		assert!(!System::has_reference(&1, ReferenceReason::<Instance1>::ExistentialDeposit));
		let _ = Other::deposit_creating(&1, 100);
		assert_eq!(System::providers(&1), 2);

		Native::make_free_balance_be(&1, 0);
		assert!(!System::has_reference(&1, ReferenceReason::<()>::ExistentialDeposit));
		assert!(System::has_reference(&1, ReferenceReason::<Instance1>::ExistentialDeposit));
		assert_eq!(Other::free_balance(1), 100);
	});
}

#[test]
fn leftovers_are_dropped_when_the_other_instance_leaves() {
	new_test_ext().execute_with(|| {
		let _ = Native::deposit_creating(&1, 100);
		let _ = Native::deposit_creating(&2, 100);
		let _ = Other::deposit_creating(&1, 100);

		// The other balance is a reason for the account to exist.
		assert_ok!(<Native as Currency<_>>::transfer(&1, &2, 95, AllowDeath));
		assert_eq!(Native::free_balance(1), 5);
		assert_eq!(Native::total_issuance(), 200);

		// Without it, what is left of the native one is dropped.
		assert_ok!(<Other as Currency<_>>::transfer(&1, &2, 100, AllowDeath));
		assert!(!System::account_exists(&1));
		assert_eq!(Native::total_issuance(), 195);
		assert_eq!(Other::total_issuance(), 100);
	});
}
