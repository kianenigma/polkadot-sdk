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

//! Tests that evictable references, of which anyone can place many on an account, do not get in the
//! way of anything that this pallet does.

use super::*;
use crate::{AccountData, ReferenceReason};
use frame_support::{
	assert_noop, assert_ok,
	traits::{
		fungible::{InspectFreeze, MutateFreeze, MutateHold},
		Currency, Get, ReservableCurrency, WithdrawReasons,
	},
};
use sp_runtime::DispatchError;

const ID_1: LockIdentifier = *b"1       ";

/// Account 1 has a balance of 100, and as many references by others as possible.
fn with_many_references(f: impl Fn() -> AccountData<u64>) {
	ExtBuilder::default().monied(true).build_and_execute_with(|| {
		Balances::make_free_balance_be(&1, 100);
		let max: u32 = <Test as frame_system::Config>::MaxConsumers::get();
		for _ in 0..max * 2 {
			assert_ok!(System::add_test_consumer(&1));
		}
		assert!(!System::has_reference(&1, ReferenceReason::<()>::Encumbered));

		let account = f();
		assert!(account.reserved + account.frozen > 0);
		assert!(System::has_reference(&1, ReferenceReason::<()>::Encumbered));
		assert_eq!(System::consumers(&1), max * 2 + 1);
	});
}

#[test]
fn lock_works_with_many_references() {
	with_many_references(|| {
		Balances::set_lock(ID_1, &1, 20, WithdrawReasons::all());
		assert_eq!(Balances::locks(&1)[0].amount, 20);
		assert_eq!(get_test_account_data(1).frozen, 20);
		assert_noop!(
			Balances::transfer_allow_death(frame_system::RawOrigin::Signed(1).into(), 2, 90),
			DispatchError::Token(TokenError::Frozen)
		);
		get_test_account_data(1)
	});
}

#[test]
fn freeze_works_with_many_references() {
	with_many_references(|| {
		assert_ok!(Balances::set_freeze(&TestId::Foo, &1, 20));
		assert_eq!(Balances::balance_frozen(&TestId::Foo, &1), 20);
		get_test_account_data(1)
	});
}

#[test]
fn hold_works_with_many_references() {
	with_many_references(|| {
		assert_ok!(Balances::hold(&TestId::Foo, &1, 50));
		get_test_account_data(1)
	});
}

#[test]
fn reserve_works_with_many_references() {
	with_many_references(|| {
		assert_ok!(Balances::reserve(&1, 20));
		get_test_account_data(1)
	});
}
