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

//! Tests for how a balance references its account.

use super::*;
use crate::{AccountData, ExtraFlags, ReferenceReason, TotalIssuance};
use frame_support::{
	assert_noop, assert_ok,
	traits::{
		fungible::{Inspect, Mutate, MutateFreeze, MutateHold},
		tokens::{DepositConsequence, Precision, Preservation::Expendable, Provenance},
		Currency, LockableCurrency, WithdrawReasons,
	},
};
use frame_system::{AccountInfo, RawOrigin, StoredReferences, UnnamedCounts};

const ALICE: u64 = 101;
const BOB: u64 = 102;
const LOCK: LockIdentifier = *b"testlock";

/// ED of 10, and Alice and Bob have 100 each.
fn build_and_execute(f: impl FnOnce()) {
	UseSystem::set(true);
	ExtBuilder::default().existential_deposit(10).build().execute_with(|| {
		let sum =
			|| frame_system::Account::<Test>::iter().map(|(_, a)| a.data.total()).sum::<u64>();
		// The issuance does not include the development accounts from genesis.
		let not_issued = sum() - TotalIssuance::<Test>::get();
		let _ = Balances::deposit_creating(&ALICE, 100);
		let _ = Balances::deposit_creating(&BOB, 100);
		f();
		assert_eq!(TotalIssuance::<Test>::get() + not_issued, sum());
		#[cfg(feature = "try-runtime")]
		Balances::do_try_state(System::block_number()).unwrap();
		UseSystem::set(false);
	});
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
		assert!(!System::account_exists(&ALICE));
	});
}

#[test]
fn balance_below_ed_is_dropped_even_if_the_account_stays() {
	for stays in [false, true] {
		build_and_execute(|| {
			if stays {
				System::add_test_sufficient(&ALICE);
			}
			let issuance = TotalIssuance::<Test>::get();
			assert_ok!(transfer(ALICE, BOB, 95));
			assert_eq!(Balances::free_balance(ALICE), 0);
			assert_eq!(TotalIssuance::<Test>::get(), issuance - 5);
			assert_eq!(references(ALICE), (false, false));
			assert_eq!(System::account_exists(&ALICE), stays);
		});
	}
}

#[test]
fn encumbered_balance_stays_without_the_ed() {
	build_and_execute(|| {
		System::add_test_provider(&ALICE);
		assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 60));
		Balances::set_lock(LOCK, &ALICE, 60, WithdrawReasons::all());

		// Only the hold covers the lock.
		assert_ok!(transfer(ALICE, BOB, 40));
		assert_eq!(references(ALICE), (false, true));
		assert_ok!(Balances::release(&TestId::Foo, &ALICE, 60, Precision::Exact));

		// Now the free balance does.
		let account = get_test_account_data(ALICE);
		assert_eq!((account.free, account.reserved, account.frozen), (60, 0, 60));
		assert_eq!(references(ALICE), (true, true));
		assert_noop!(transfer(ALICE, BOB, 1), TokenError::Frozen);
	});
}

#[test]
fn removing_the_ed_needs_another_provider() {
	build_and_execute(|| {
		assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 50));
		// A sufficient reference is not enough.
		System::add_test_sufficient(&ALICE);
		assert_noop!(transfer(ALICE, BOB, 45), TokenError::Frozen);
		System::add_test_provider(&ALICE);
		assert_ok!(transfer(ALICE, BOB, 45));
		assert_eq!(references(ALICE), (false, true));

		// The balance does not provide for the account anymore, so what is left can be spent too.
		assert_eq!(Balances::free_balance(ALICE), 5);
		assert_ok!(transfer(ALICE, BOB, 5));
		assert_eq!(references(ALICE), (false, true));
	});
}

#[test]
fn account_without_a_balance_is_not_endowed() {
	build_and_execute(|| {
		assert_ok!(transfer(ALICE, BOB, 100));
		assert!(!System::account_exists(&ALICE));
		System::reset_events();

		// A pallet can do this when it is told that the account was killed.
		assert_ok!(Balances::release_all(&TestId::Foo, &ALICE, Precision::BestEffort));

		let is_endowed =
			|event| matches!(event, RuntimeEvent::Balances(crate::Event::Endowed { .. }));
		assert!(!System::events().into_iter().any(|record| is_endowed(record.event)));
		assert!(!System::account_exists(&ALICE));
	});
}

#[test]
#[cfg_attr(debug_assertions, should_panic = "errored in mutate_account")]
fn lock_does_not_create_an_account() {
	build_and_execute(|| {
		assert_ok!(transfer(ALICE, BOB, 100));
		// This cannot return an error.
		Balances::set_lock(LOCK, &ALICE, 5, WithdrawReasons::all());
		assert!(!System::account_exists(&ALICE));
	});
}

#[test]
fn hold_needs_a_provider() {
	build_and_execute(|| {
		System::add_test_sufficient(&ALICE);
		assert_ok!(transfer(ALICE, BOB, 100));
		assert!(Balances::hold(&TestId::Foo, &ALICE, 5).is_err());
	});
}

mod changed_ed {
	use super::*;

	#[test]
	fn references_of_others_stay_the_same() {
		build_and_execute(|| {
			System::add_test_provider(&ALICE);
			assert_eq!(System::providers(&ALICE), 2);

			// Balance is now below the ED.
			EXISTENTIAL_DEPOSIT.with(|v| v.replace(200));
			assert_eq!(references(ALICE), (true, false));
			assert_ok!(<Balances as Mutate<_>>::transfer(&ALICE, &BOB, 100, Expendable));
			assert_eq!(references(ALICE), (false, false));
			assert_eq!(System::providers(&ALICE), 1);

			// And now it is not.
			EXISTENTIAL_DEPOSIT.with(|v| v.replace(1));
			assert_ok!(transfer(BOB, ALICE, 100));
			assert_eq!(references(ALICE), (true, false));
			assert_eq!(System::providers(&ALICE), 2);
		});
	}

	#[test]
	fn encumbered_account_still_works() {
		build_and_execute(|| {
			assert_ok!(Balances::hold(&TestId::Foo, &ALICE, 50));
			EXISTENTIAL_DEPOSIT.with(|v| v.replace(200));

			// Everything that does not take from the free balance works.
			assert_ok!(Balances::release(&TestId::Foo, &ALICE, 10, Precision::Exact));
			assert_ok!(Balances::set_freeze(&TestId::Foo, &ALICE, 20));
			assert_ok!(Balances::thaw(&TestId::Foo, &ALICE));
			assert_ok!(transfer(BOB, ALICE, 100));
			assert_eq!(references(ALICE), (true, true));
			assert_eq!(get_test_account_data(ALICE).free, 160);

			// The balance is still needed, so it cannot be taken.
			assert_noop!(transfer(ALICE, BOB, 10), TokenError::Frozen);
			assert_ok!(Balances::release(&TestId::Foo, &ALICE, 40, Precision::Exact));
			assert_eq!(references(ALICE), (true, false));
		});
	}
}

mod system_owned {
	use super::*;

	#[test]
	fn pot_does_not_need_the_ed() {
		build_and_execute(|| {
			const POT: u64 = 103;
			assert_noop!(transfer(ALICE, POT, 3), TokenError::BelowMinimum);
			assert_ok!(System::add_reference(&POT, pots::ReferenceReason::Pot));

			// Any amount can come and go.
			assert_eq!(
				<Balances as Inspect<_>>::can_deposit(&POT, 3, Provenance::Extant),
				DepositConsequence::Success
			);
			assert_ok!(transfer(ALICE, POT, 3));
			let _ = Balances::deposit_creating(&POT, 1);
			assert_eq!(Balances::free_balance(POT), 4);
			assert_ok!(<Balances as Mutate<_>>::transfer(&POT, &BOB, 3, Expendable));
			assert_eq!(Balances::free_balance(POT), 1);
			assert_ok!(<Balances as Mutate<_>>::transfer(&POT, &BOB, 1, Expendable));
			assert!(System::account_exists(&POT));

			// Funds that are left do not disappear when the pallet lets go of the account.
			assert_ok!(transfer(ALICE, POT, 3));
			assert_eq!(references(POT), (true, false));
			assert_ok!(System::remove_reference(&POT, pots::ReferenceReason::Pot));
			assert_eq!(Balances::free_balance(POT), 3);
			assert_ok!(<Balances as Mutate<_>>::transfer(&POT, &BOB, 3, Expendable));
			assert!(!System::account_exists(&POT));
		});
	}
}

mod naming {
	use super::*;

	/// Store Alice the way that accounts were stored before references had names.
	fn store_old(consumers: u32, providers: u32, data: (u64, u64, u64), flags: ExtraFlags) {
		let (free, reserved, frozen) = data;
		let counts = UnnamedCounts { consumers, providers, sufficients: 0 };
		frame_system::Account::<Test>::insert(
			ALICE,
			AccountInfo {
				nonce: 7,
				references: StoredReferences::Unnamed(counts),
				data: AccountData { free, reserved, frozen, flags },
			},
		);
		TotalIssuance::<Test>::mutate(|issuance| *issuance = *issuance - 100 + free + reserved);
	}

	#[test]
	fn balance_references_are_named() {
		// (consumers, providers, (free, reserved, frozen)) -> (consumers, providers) without name.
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
				store_old(consumers, providers, data, Default::default());
				assert_ok!(System::poke_account(
					RawOrigin::Signed(BOB).into(),
					ALICE,
					Default::default()
				));

				let account = frame_system::Account::<Test>::get(ALICE);
				assert_eq!(account.nonce, 7);
				assert_eq!((account.data.free, account.data.reserved, account.data.frozen), data);
				let expected = (data.0 >= 10, data.1 + data.2 > 0);
				assert_eq!(references(ALICE), expected);
				assert_eq!(
					(
						System::consumers(&ALICE) - expected.1 as u32,
						System::providers(&ALICE) - expected.0 as u32
					),
					unnamed,
					"{consumers} {providers} {data:?}"
				);
			});
		}
	}

	/// See `ensure_upgraded`: these did not count a consumer for reserved balance.
	#[test]
	fn not_upgraded_account_works() {
		build_and_execute(|| {
			// The consumer belongs to something else.
			store_old(1, 1, (100, 50, 0), ExtraFlags::old_logic());
			assert_eq!(references(ALICE), (true, true));
			assert_eq!(System::consumers(&ALICE), 2);

			assert_ok!(transfer(ALICE, BOB, 10));
			assert!(get_test_account_data(ALICE).flags.is_new_logic());
			assert_eq!(references(ALICE), (true, true));
			assert_eq!(System::consumers(&ALICE), 2);
		});
	}

	#[test]
	fn ordinary_account_can_be_closed() {
		build_and_execute(|| {
			store_old(0, 1, (100, 0, 0), Default::default());
			assert_ok!(transfer(ALICE, BOB, 100));
			assert!(!System::account_exists(&ALICE));
		});
	}

	#[test]
	fn unexplained_consumer_keeps_the_account() {
		build_and_execute(|| {
			store_old(1, 1, (100, 0, 0), Default::default());
			assert_noop!(transfer(ALICE, BOB, 100), TokenError::Frozen);
			assert_ok!(transfer(ALICE, BOB, 90));
			assert_eq!(System::consumers(&ALICE), 1);
		});
	}
}
