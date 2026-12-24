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

//! Tests for how the balance references an account, and for what happens to a balance below the ED.

use super::*;
use crate::{AccountData, ExtraFlags, Freezes, Holds, Locks, ReferenceReason, TotalIssuance};
use frame_support::{
	assert_noop, assert_ok,
	traits::{
		fungible::{Inspect, InspectFreeze, Mutate, MutateFreeze, MutateHold},
		tokens::{DepositConsequence, Fortitude::Polite, Precision, Preservation::*, Provenance},
		Currency, LockableCurrency, ReservableCurrency, WithdrawReasons,
	},
};
use frame_system::{AccountReferences, RawOrigin};
use sp_runtime::DispatchError;

const ALICE: u64 = 101;
const BOB: u64 = 102;
const LOCK: LockIdentifier = *b"testlock";

/// ED of 10, and Alice and Bob have 100 each. Balances below the ED can stay.
fn build_and_execute(f: impl FnOnce()) {
	ExtBuilder::default().existential_deposit(10).build().execute_with(|| {
		UseSystem::set(true);
		KeepLeftovers::set(true);
		Balances::make_free_balance_be(&ALICE, 100);
		Balances::make_free_balance_be(&BOB, 100);
		f();
		ensure_issuance();
		#[cfg(feature = "try-runtime")]
		Balances::do_try_state(System::block_number()).unwrap();
		KeepLeftovers::set(false);
		UseSystem::set(false);
	});
}

fn ensure_issuance() {
	let sum = frame_system::Account::<Test>::iter().map(|(_, a)| a.data.total()).sum::<u64>();
	assert_eq!(TotalIssuance::<Test>::get(), sum);
}

fn references(who: u64) -> (bool, bool) {
	(
		System::has_reference(&who, ReferenceReason::<()>::ExistentialDeposit),
		System::has_reference(&who, ReferenceReason::<()>::Encumbered),
	)
}

fn transfer(from: u64, to: u64, amount: u64) -> DispatchResult {
	Balances::transfer_allow_death(RawOrigin::Signed(from).into(), to, amount)
}

#[test]
fn references_follow_the_balance() {
	build_and_execute(|| {
		assert_eq!(references(ALICE), (true, false));
		assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 20));
		assert_eq!(references(ALICE), (true, true));
		assert_ok!(Balances::set_freeze(&TestId::Foo, &ALICE, 20));
		assert_ok!(Balances::release(&TestId::Foo, &ALICE, 20, Precision::Exact));
		assert_eq!(references(ALICE), (true, true));
		Balances::set_lock(LOCK, &ALICE, 5, WithdrawReasons::all());
		assert_ok!(Balances::thaw(&TestId::Foo, &ALICE));
		assert_eq!(references(ALICE), (true, true));
		Balances::remove_lock(LOCK, &ALICE);
		assert_eq!(references(ALICE), (true, false));

		assert_ok!(transfer(ALICE, BOB, 100));
		assert_eq!(references(ALICE), (false, false));
		assert!(!System::account_exists(&ALICE));
	});
}

#[test]
fn balance_below_ed_is_dropped_with_the_account() {
	build_and_execute(|| {
		let issuance = TotalIssuance::<Test>::get();
		assert_ok!(transfer(ALICE, BOB, 95));
		assert!(!System::account_exists(&ALICE));
		assert_eq!(TotalIssuance::<Test>::get(), issuance - 5);
	});
}

#[test]
fn balance_below_ed_stays_while_the_account_exists() {
	build_and_execute(|| {
		let issuance = TotalIssuance::<Test>::get();
		assert_ok!(System::add_sufficient_item(&ALICE));

		// Can go below the ED, all the way to zero and back.
		assert_ok!(transfer(ALICE, BOB, 95));
		assert_eq!(Balances::free_balance(ALICE), 5);
		assert_eq!(references(ALICE), (false, false));
		assert_eq!(<Balances as Inspect<_>>::reducible_balance(&ALICE, Expendable, Polite), 5);
		assert_ok!(transfer(ALICE, BOB, 5));
		assert_eq!(Balances::free_balance(ALICE), 0);
		assert_eq!(
			<Balances as Inspect<_>>::can_deposit(&ALICE, 3, Provenance::Extant),
			DepositConsequence::Success
		);
		assert_ok!(transfer(BOB, ALICE, 3));
		assert_eq!(Balances::free_balance(ALICE), 3);
		assert_ok!(<Balances as Mutate<_>>::mint_into(&ALICE, 1));
		let _ = <Balances as Currency<_>>::deposit_creating(&ALICE, 1);
		assert_eq!(Balances::free_balance(ALICE), 5);
		assert_eq!(TotalIssuance::<Test>::get(), issuance + 2);

		// Is dropped when the other reason goes away.
		assert_eq!(System::remove_sufficient_item(&ALICE), frame_system::AccountStatus::Deleted);
		assert_eq!(Balances::free_balance(ALICE), 0);
		assert_eq!(TotalIssuance::<Test>::get(), issuance + 2 - 5);

		// A new account still needs the ED.
		assert_noop!(transfer(BOB, ALICE, 3), TokenError::BelowMinimum);
	});
}

#[test]
fn frozen_balance_stays_when_the_last_hold_is_released() {
	build_and_execute(|| {
		System::add_sufficient_item(&ALICE).unwrap();
		System::inc_providers(&ALICE);
		assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 60));
		Balances::set_lock(LOCK, &ALICE, 60, WithdrawReasons::all());

		// Only the hold covers the lock.
		assert_ok!(transfer(ALICE, BOB, 40));
		assert_eq!(Balances::free_balance(ALICE), 0);
		assert_ok!(Balances::release(&TestId::Foo, &ALICE, 60, Precision::Exact));

		// Now the free balance does.
		let account = get_test_account_data(ALICE);
		assert_eq!((account.free, account.reserved, account.frozen), (60, 0, 60));
		assert_noop!(transfer(ALICE, BOB, 1), TokenError::Frozen);
	});
}

#[test]
fn removing_the_ed_needs_another_provider() {
	build_and_execute(|| {
		assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 50));
		// A sufficient item is not enough.
		assert_ok!(System::add_sufficient_item(&ALICE));
		assert_noop!(transfer(ALICE, BOB, 45), TokenError::Frozen);
		System::inc_providers(&ALICE);
		assert_ok!(transfer(ALICE, BOB, 45));
		assert_eq!(references(ALICE), (false, true));
	});
}

#[test]
fn lock_does_not_create_an_account() {
	build_and_execute(|| {
		assert_ok!(transfer(ALICE, BOB, 100));
		// `set_lock` cannot return an error, so this is only noticed in debug builds.
		let _ = std::panic::catch_unwind(|| {
			Balances::set_lock(LOCK, &ALICE, 5, WithdrawReasons::all())
		});
		assert!(!System::account_exists(&ALICE));
		Locks::<Test>::remove(ALICE);
	});
}

#[test]
fn changing_the_ed_does_not_change_the_references_of_others() {
	build_and_execute(|| {
		System::inc_providers(&ALICE);
		assert_eq!(System::providers(&ALICE), 2);

		// Balance is now below the ED.
		EXISTENTIAL_DEPOSIT.with(|v| v.replace(200));
		assert_ok!(<Balances as Mutate<_>>::transfer(&ALICE, &BOB, 100, Expendable));
		assert_eq!(references(ALICE), (false, false));
		assert_eq!(System::providers(&ALICE), 1);

		// And now it is not.
		EXISTENTIAL_DEPOSIT.with(|v| v.replace(1));
		assert_ok!(transfer(BOB, ALICE, 100));
		assert_eq!(references(ALICE), (true, false));
		assert_eq!(System::providers(&ALICE), 2);
		EXISTENTIAL_DEPOSIT.with(|v| v.replace(10));
	});
}

#[test]
fn raised_ed_does_not_block_an_encumbered_account() {
	build_and_execute(|| {
		assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 50));
		EXISTENTIAL_DEPOSIT.with(|v| v.replace(200));

		// Everything that does not take from the free balance works.
		assert_ok!(Balances::release(&TestId::Foo, &ALICE, 10, Precision::Exact));
		assert_ok!(Balances::set_freeze(&TestId::Foo, &ALICE, 20));
		assert_ok!(Balances::thaw(&TestId::Foo, &ALICE));
		assert_eq!(references(ALICE), (true, true));
		assert_eq!(get_test_account_data(ALICE).free, 60);

		// The balance is still needed, so it cannot be taken.
		assert_noop!(transfer(ALICE, BOB, 10), TokenError::Frozen);
		assert_ok!(Balances::release(&TestId::Foo, &ALICE, 40, Precision::Exact));
		assert_eq!(references(ALICE), (true, false));
		EXISTENTIAL_DEPOSIT.with(|v| v.replace(10));
	});
}

mod upgrade {
	use super::*;

	/// Store Alice the way that accounts were stored before references had names.
	fn store_unnamed(consumers: u32, providers: u32, data: (u64, u64, u64)) {
		let (free, reserved, frozen) = data;
		frame_system::Account::<Test>::insert(
			ALICE,
			frame_system::AccountInfo {
				nonce: 7,
				references: AccountReferences::legacy(consumers, providers, 0),
				data: AccountData {
					free,
					reserved,
					frozen,
					flags: ExtraFlags::unnamed_references(),
				},
			},
		);
		TotalIssuance::<Test>::mutate(|issuance| *issuance = *issuance - 100 + free + reserved);
	}

	#[test]
	fn balance_references_are_named() {
		// (consumers, providers, (free, reserved, frozen)) -> (consumers, providers) left unnamed.
		for (consumers, providers, data, unnamed) in [
			// Ordinary account.
			(0, 1, (100, 0, 0), (0, 0)),
			// With an encumbered balance.
			(1, 1, (100, 50, 0), (0, 0)),
			(1, 1, (100, 0, 50), (0, 0)),
			// With references of others.
			(3, 2, (100, 50, 50), (2, 1)),
			(3, 2, (100, 0, 0), (3, 1)),
			// Without the ED, thanks to another provider.
			(1, 1, (0, 50, 0), (0, 1)),
			// With a reference missing.
			(0, 1, (100, 50, 0), (0, 0)),
		] {
			build_and_execute(|| {
				store_unnamed(consumers, providers, data);
				assert_ok!(Balances::upgrade_accounts(RawOrigin::Signed(BOB).into(), vec![ALICE]));

				let account = frame_system::Account::<Test>::get(ALICE);
				assert_eq!(account.nonce, 7);
				assert_eq!((account.data.free, account.data.reserved, account.data.frozen), data);
				let left = account.references;
				assert_eq!(
					(left.legacy_consumers.into(), left.legacy_providers.into()),
					unnamed,
					"{consumers} {providers} {data:?}"
				);
				assert_eq!(references(ALICE), (data.0 >= 10, data.1 + data.2 > 0));

				// Only happens once.
				assert!(!Balances::ensure_upgraded(&ALICE));
				// Make the genesis checks happy, since these were not set up.
				Holds::<Test>::remove(ALICE);
				Freezes::<Test>::remove(ALICE);
			});
		}
	}

	#[test]
	fn hold_on_unnamed_account_names_the_references() {
		build_and_execute(|| {
			store_unnamed(2, 1, (100, 0, 0));
			assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 50));
			assert!(get_test_account_data(ALICE).flags.has_named_references());
			assert_eq!(references(ALICE), (true, true));
			assert_eq!(System::references(&ALICE).legacy_providers, 0);
			assert_eq!(System::references(&ALICE).legacy_consumers, 2);
		});
	}

	#[test]
	fn ordinary_account_can_still_be_closed() {
		build_and_execute(|| {
			store_unnamed(0, 1, (100, 0, 0));
			assert_ok!(transfer(ALICE, BOB, 100));
			assert!(!System::account_exists(&ALICE));
		});
	}

	#[test]
	fn unexplained_consumer_keeps_the_account() {
		build_and_execute(|| {
			store_unnamed(1, 1, (100, 0, 0));
			assert_noop!(transfer(ALICE, BOB, 100), TokenError::Frozen);
			assert_ok!(transfer(ALICE, BOB, 90));
			assert_eq!(System::references(&ALICE).legacy_consumers, 1);
		});
	}
}

#[test]
fn hold_needs_a_provider() {
	build_and_execute(|| {
		assert_ok!(System::add_sufficient_item(&ALICE));
		assert_ok!(transfer(ALICE, BOB, 95));
		assert!(Balances::hold(&TestId::Foo, &ALICE, 5).is_err());
		assert_noop!(Balances::reserve(&ALICE, 5), DispatchError::NoProviders);
		assert_eq!(Balances::balance_frozen(&TestId::Foo, &ALICE), 0);
	});
}
