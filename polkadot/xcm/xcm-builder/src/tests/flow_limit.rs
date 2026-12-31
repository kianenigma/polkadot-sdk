// Copyright (C) Parity Technologies (UK) Ltd.
// This file is part of Polkadot.

// Polkadot is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// Polkadot is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with Polkadot.  If not, see <http://www.gnu.org/licenses/>.

//! Tests of [`FlowLimitedTransactor`]: each move and its note happen together or not at all.

use super::*;
use frame_support::{
	assert_ok,
	storage::unhashed,
	traits::{Equals, FlowLimit},
};
use sp_runtime::{DispatchError, DispatchResult};

/// What is in the only account, in storage so that it can be rolled back.
const BALANCE: &[u8] = b"balance";
/// What was noted, over all lanes.
const NOTED: &[u8] = b"noted";

const CAP: u128 = 100;

fn balance() -> u128 {
	unhashed::get_or_default(BALANCE)
}

fn noted() -> u128 {
	unhashed::get_or_default(NOTED)
}

struct AnyLane;
impl XcmFlowLane for AnyLane {
	fn withdraw(_: AssetId) -> Self {
		Self
	}
	fn deposit(_: AssetId) -> Self {
		Self
	}
	fn reserve_release(_: AssetId, _: Location) -> Self {
		Self
	}
}

struct Limiter;
impl FlowLimit<AnyLane, u128> for Limiter {
	fn note(_: AnyLane, amount: u128) -> DispatchResult {
		let total = noted() + amount;
		if total > CAP {
			return Err(DispatchError::Other("over the cap"));
		}
		unhashed::put(NOTED, &total);
		Ok(())
	}

	fn note_on_behalf(_: AnyLane, _: u128) -> DispatchResult {
		unreachable!("XCM moves what belongs to its origin")
	}
}

/// One account. A deposit below 10 into an empty account fails.
struct Account;
impl TransactAsset for Account {
	fn deposit_asset(
		what: AssetsInHolding,
		_: &Location,
		_: Option<&XcmContext>,
	) -> Result<(), (AssetsInHolding, XcmError)> {
		let amount = amount_of(&what);
		if balance() + amount < 10 {
			return Err((what, XcmError::FailedToTransactAsset("below the minimum")));
		}
		unhashed::put(BALANCE, &(balance() + amount));
		Ok(())
	}

	fn withdraw_asset(
		what: &Asset,
		_: &Location,
		_: Option<&XcmContext>,
	) -> Result<AssetsInHolding, XcmError> {
		let Fungible(amount) = what.fun else { return Err(XcmError::AssetNotFound) };
		let left = balance()
			.checked_sub(amount)
			.ok_or(XcmError::FailedToTransactAsset("insufficient balance"))?;
		unhashed::put(BALANCE, &left);
		Ok(asset_to_holding(what.clone()))
	}
}

type Limited = FlowLimitedTransactor<
	Account,
	Limiter,
	AnyLane,
	Equals<AssetIdOfHere>,
	frame_support::traits::Nothing,
	Equals<Trap>,
>;

frame_support::parameter_types! {
	pub AssetIdOfHere: AssetId = AssetId(Here.into());
	pub Trap: Location = GeneralIndex(1).into();
}

fn amount_of(what: &AssetsInHolding) -> u128 {
	what.fungible.values().map(|imbalance| imbalance.amount()).sum()
}

fn withdraw(amount: u128) -> Result<AssetsInHolding, XcmError> {
	Limited::withdraw_asset(&(Here, amount).into(), &Here.into(), None)
}

fn deposit(amount: u128) -> Result<(), (AssetsInHolding, XcmError)> {
	Limited::deposit_asset(asset_to_holding((Here, amount).into()), &Here.into(), None)
}

#[test]
fn a_withdrawal_and_its_note_happen_together() {
	sp_io::TestExternalities::default().execute_with(|| {
		// Given
		unhashed::put(BALANCE, &1_000u128);

		// When: it fits.
		assert_ok!(withdraw(60));

		// Then
		assert_eq!((balance(), noted()), (940, 60));

		// When: it is over the limit.
		assert!(withdraw(41).is_err());

		// Then: nothing moved.
		assert_eq!((balance(), noted()), (940, 60));
	});
}

#[test]
fn a_withdrawal_the_account_cannot_cover_never_reaches_the_limit() {
	sp_io::TestExternalities::default().execute_with(|| {
		// Given: an amount that is over both the balance and the limit.
		unhashed::put(BALANCE, &50u128);

		// Then: it fails for the balance.
		let error = withdraw(1_000).unwrap_err();
		assert_eq!(error, XcmError::FailedToTransactAsset("insufficient balance"));
		assert_eq!((balance(), noted()), (50, 0));
	});
}

#[test]
fn a_failed_deposit_is_not_counted_and_returns_the_assets() {
	sp_io::TestExternalities::default().execute_with(|| {
		// When: the first try fails, as in the first pass of the executor.
		let (returned, _) = deposit(5).unwrap_err();

		// Then
		assert_eq!(amount_of(&returned), 5);
		assert_eq!((balance(), noted()), (0, 0));

		// When: the account exists now, and the deposit is tried again.
		assert_ok!(deposit(10));
		assert_ok!(Limited::deposit_asset(returned, &Here.into(), None));

		// Then: it is counted once.
		assert_eq!((balance(), noted()), (15, 15));
	});
}

#[test]
fn a_refused_deposit_returns_the_assets() {
	sp_io::TestExternalities::default().execute_with(|| {
		let (returned, _) = deposit(101).unwrap_err();

		assert_eq!(amount_of(&returned), 101);
		assert_eq!((balance(), noted()), (0, 0));
	});
}

#[test]
fn a_deposit_that_must_not_be_refused_is_not_noted() {
	sp_io::TestExternalities::default().execute_with(|| {
		// Given: nothing is left of the limit.
		assert_ok!(deposit(CAP));

		// When
		assert_ok!(Limited::deposit_asset(asset_to_holding((Here, 20).into()), &Trap::get(), None));

		// Then
		assert_eq!((balance(), noted()), (CAP + 20, CAP));
	});
}
