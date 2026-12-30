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

//! Limits how much value XCM can move per unit of time.
//!
//! Every XCM that moves assets here does so through the executor's asset transactor: messages from
//! other chains and bridges, and local executions through `pallet-xcm` and its precompile.
//! [`FlowLimitedTransactor`] wraps the transactor, so it sees all of them, and notes with a
//! [`FlowLimit`]:
//!
//! - what is taken out of any account, per asset ([`XcmFlowLane::withdraw`]);
//! - what is put into any account, per asset ([`XcmFlowLane::deposit`]);
//! - what is released from the account of a holder of reserves, per asset and holder
//!   ([`XcmFlowLane::reserve_release`]).
//!
//! Not seen:
//!
//! - calls dispatched by `Transact`. They move value through their own pallets, and are only
//!   limited where those have lanes. In particular, a chain that can dispatch calls as its own
//!   account here can move its reserves with an ordinary transfer, which is not noted on the
//!   reserve release lane. Not handled yet;
//! - what `ExchangeAsset` buys. The asset exchanger takes it out of a pool's account straight into
//!   the message's holding, without the transactor, so it is never noted on the withdraw lane, and
//!   can leave by a teleport, which is not noted either. Not handled yet.
//!
//! The executor turns a refusal into an ordinary failure of the message. For a message from another
//! chain that would strand the funds, since the sending chain has already burned its side. So the
//! runtime should wrap its message processor in one that keeps refused messages, if its limiter
//! has one. A local execution over a limit fails, and the extrinsic with it.
//!
//! ## Where it sits
//!
//! ```text
//!    another chain                    an account, a contract, governance
//!         |                                         |
//!         | XCM                                     | execute, transfer_assets,
//!         v                                         | claim_assets, ...
//!   message queue                                   v
//!    keeps messages and                         pallet-xcm
//!    runs them, block by block                      |
//!         |                                         |
//!         | process_message                         |
//!         v                                         |
//!   wrapper that keeps                              |
//!   refused messages                                |
//!         |                                         |
//!         v                                         |
//!   ProcessXcmMessage                               |
//!         |                                         |
//!         +------> XcmExecutor: runs the program <--+
//!                    |
//!                    | withdraw_asset, deposit_asset, transfer_asset, ...
//!                    v
//!              FlowLimitedTransactor ---- note(lane, amount) ----> FlowLimit
//!                    |               <--- ok, or refused ---------
//!                    |
//!                    | the same calls
//!                    v
//!              the runtime's own transactors: balances, assets, ERC-20s, ...
//! ```
//!
//! When a note is refused, the transactor returns an error, the instruction fails, and the program
//! stops there. What follows depends on who ran it:
//!
//! - **The message queue:** the wrapper around `ProcessXcmMessage` sees that a limit was the
//!   reason, rolls back the message and keeps it. It comes with the limiter.
//! - **`pallet-xcm`:** the call returns an error, and the extrinsic is rolled back. The message
//!   queue has no part in this, and nothing is kept.
//!
//! These are all the ways to get here:
//!
//! - **A message from another chain:** the relay chain, a sibling, or a bridge. The queue runs it.
//! - **`execute_overweight` of the message queue:** anyone can use it to run a message that the
//!   queue set aside for its weight.
//! - **`execute` of `pallet-xcm`:** an account runs any program it likes. Contracts can do the same
//!   through the precompile.
//! - **The other calls of `pallet-xcm` that move assets:** all kinds of transfers and teleports,
//!   and `claim_assets`. They put a program together and run it in the same way.
//! - **Delivery fees:** a call that sends a message, such as `send` of `pallet-xcm`, takes them
//!   from the account with a `withdraw_asset`, without running a program.
//!
//! ## Order and transactional context
//!
//! [`FlowLimit`] asks to be called last, and in a transactional context. The transactor makes each
//! move and its note one storage transaction, so either both happen or neither:
//!
//! - **Out of an account, and transfers:** the move comes first. A message that asks for more than
//!   the account has then fails as usual, and never reaches the limit.
//! - **Into an account:** the note comes first, since a refusal has to give the assets back to the
//!   message's holding, and a deposit consumes them. If the deposit then fails, its note is rolled
//!   back. The executor tries failed deposits a second time, which would otherwise count twice. So
//!   a full lane also refuses a deposit that would have failed anyway, such as one below the
//!   minimum balance.
//!
//! What is rolled back beyond a single move depends on the context:
//!
//! - Within a message, the executor must run instructions through a real
//!   `Config::TransactionalProcessor` such as [`crate::FrameTransactionalProcessor`]. With `()`, an
//!   instruction that moves several assets and fails on a later one keeps the earlier ones.
//! - A local `pallet-xcm` execution fails the extrinsic if the message is incomplete, which rolls
//!   back the whole call.
//!
//! A note in an instruction that succeeded stays even if a later instruction fails. That is
//! intended: the assets did leave the account, into the message's holding, and are trapped there.

use core::marker::PhantomData;
use frame_support::{
	storage::{transactional::with_transaction_opaque_err, TransactionOutcome},
	traits::{Contains, FlowLimit},
};
use sp_weights::Weight;
use xcm::prelude::*;
use xcm_executor::{traits::TransactAsset, AssetsInHolding};

const LOG_TARGET: &str = "xcm::flow-limit";

/// The lanes [`FlowLimitedTransactor`] notes, made by the runtime's lane type.
///
/// Limits are stored by the encoded lane, so lanes should hold the types of a fixed XCM version,
/// not the latest one. A new XCM version then fails to compile in the implementation, instead of
/// silently changing the encoding of every lane that has a limit.
pub trait XcmFlowLane {
	/// `asset` taken out of any account here by XCM.
	fn withdraw(asset: AssetId) -> Self;
	/// `asset` put into any account here by XCM.
	fn deposit(asset: AssetId) -> Self;
	/// `asset` released from the account of `holder`, which holds the reserves of another chain.
	fn reserve_release(asset: AssetId, holder: Location) -> Self;
}

/// Wraps the asset transactor `Inner` and notes with `Limiter` the fungible assets that XCM moves.
///
/// - Assets in `LimitedAssets` are noted on [`XcmFlowLane::withdraw`] when taken out of an account,
///   and on [`XcmFlowLane::deposit`] when put into one, whoever the account belongs to. A transfer
///   between two accounts here is both.
/// - Any asset taken out of the account of a location in `ReserveHolders` is also noted on
///   [`XcmFlowLane::reserve_release`]. `ReserveHolders` should contain the locations whose accounts
///   hold the reserves of other chains, and not the accounts of users.
/// - What is put into the accounts of `UnlimitedReceivers` is not noted. It must contain every
///   account that XCM pays into without handling a failure, because a refusal would burn the
///   assets: the one that holds trapped assets, and the one that receives fees. Taking assets out
///   of these accounts is noted as usual.
///
/// Everything else passes through unchanged.
pub struct FlowLimitedTransactor<
	Inner,
	Limiter,
	Lane,
	LimitedAssets,
	ReserveHolders,
	UnlimitedReceivers,
>(PhantomData<(Inner, Limiter, Lane, LimitedAssets, ReserveHolders, UnlimitedReceivers)>);

impl<
		Inner,
		Limiter: FlowLimit<Lane, u128>,
		Lane: XcmFlowLane,
		LimitedAssets: Contains<AssetId>,
		ReserveHolders: Contains<Location>,
		UnlimitedReceivers: Contains<Location>,
	> FlowLimitedTransactor<Inner, Limiter, Lane, LimitedAssets, ReserveHolders, UnlimitedReceivers>
{
	fn note(lane: Lane, what: &Asset, amount: u128) -> XcmResult {
		Limiter::note(lane, amount).map_err(|error| {
			tracing::debug!(target: LOG_TARGET, ?what, ?error, "Flow limit reached");
			XcmError::FailedToTransactAsset("flow limit reached")
		})
	}

	/// Note `what` leaving the account of `who`.
	fn note_out(what: &Asset, who: &Location) -> XcmResult {
		let Fungible(amount) = what.fun else { return Ok(()) };
		if ReserveHolders::contains(who) {
			Self::note(Lane::reserve_release(what.id.clone(), who.clone()), what, amount)?;
		}
		if LimitedAssets::contains(&what.id) {
			Self::note(Lane::withdraw(what.id.clone()), what, amount)?;
		}
		Ok(())
	}

	/// Note `what` entering the account of `who`.
	fn note_in(what: &Asset, who: &Location) -> XcmResult {
		let Fungible(amount) = what.fun else { return Ok(()) };
		if LimitedAssets::contains(&what.id) && !UnlimitedReceivers::contains(who) {
			Self::note(Lane::deposit(what.id.clone()), what, amount)?;
		}
		Ok(())
	}

	/// Run `f`, then note that `what` left the account of `who`. Both or neither.
	///
	/// `f` must take exactly `what` out of that account.
	fn note_out_after<R>(
		what: &Asset,
		who: &Location,
		f: impl FnOnce() -> Result<R, XcmError>,
	) -> Result<R, XcmError> {
		transactional(|| {
			let result = f()?;
			// If refused, `result` is dropped in here, so what dropping it does is rolled back too.
			Self::note_out(what, who)?;
			Ok(result)
		})?
	}

	/// Run `f`, then note that `what` left the account of `from` and entered that of `to`. All or
	/// nothing.
	///
	/// `f` must transfer exactly `what` between those accounts.
	fn note_transfer_after<R>(
		what: &Asset,
		from: &Location,
		to: &Location,
		f: impl FnOnce() -> Result<R, XcmError>,
	) -> Result<R, XcmError> {
		Self::note_out_after(what, from, || {
			let result = f()?;
			Self::note_in(what, to)?;
			Ok(result)
		})
	}

	/// Note that `what` enters the account of `who`, then run `f`. Both or neither.
	///
	/// `f` must put what it is given into that account. Everything it did is rolled back if it
	/// fails, so it must return all of `what` then. Transactors do, since they are given one asset
	/// at a time.
	fn note_in_before<R>(
		mut what: AssetsInHolding,
		who: &Location,
		f: impl FnOnce(AssetsInHolding) -> Result<R, (AssetsInHolding, XcmError)>,
	) -> Result<R, (AssetsInHolding, XcmError)> {
		let result = transactional(|| {
			let what = core::mem::replace(&mut what, AssetsInHolding::new());
			let noted =
				what.fungible_assets_iter().try_for_each(|asset| Self::note_in(&asset, who));
			match noted {
				Ok(()) => f(what),
				Err(error) => Err((what, error)),
			}
		});
		// If the closure did not run, `what` is still here.
		result.unwrap_or_else(|error| Err((what, error)))
	}
}

/// Run `f` in a storage transaction that is rolled back if `f` fails.
///
/// The outer error means that `f` did not run, since storage transactions can only be nested so
/// deep. It has nothing to do with limits or assets. [`crate::FrameTransactionalProcessor`] returns
/// the same one for this.
fn transactional<R, E>(f: impl FnOnce() -> Result<R, E>) -> Result<Result<R, E>, XcmError> {
	with_transaction_opaque_err(|| match f() {
		Ok(result) => TransactionOutcome::Commit(Ok(result)),
		Err(error) => TransactionOutcome::Rollback(Err(error)),
	})
	.map_err(|()| XcmError::ExceedsStackLimit)
}

impl<
		Inner: TransactAsset,
		Limiter: FlowLimit<Lane, u128>,
		Lane: XcmFlowLane,
		LimitedAssets: Contains<AssetId>,
		ReserveHolders: Contains<Location>,
		UnlimitedReceivers: Contains<Location>,
	> TransactAsset
	for FlowLimitedTransactor<Inner, Limiter, Lane, LimitedAssets, ReserveHolders, UnlimitedReceivers>
{
	// Every method calls the same one of `Inner`. The two variants, with and without surplus, are
	// not interchangeable: a transactor may only implement one, as the one for ERC-20s does.

	fn can_check_in(origin: &Location, what: &Asset, context: &XcmContext) -> XcmResult {
		Inner::can_check_in(origin, what, context)
	}

	fn check_in(origin: &Location, what: &Asset, context: &XcmContext) {
		Inner::check_in(origin, what, context)
	}

	fn can_check_out(dest: &Location, what: &Asset, context: &XcmContext) -> XcmResult {
		Inner::can_check_out(dest, what, context)
	}

	fn check_out(dest: &Location, what: &Asset, context: &XcmContext) {
		Inner::check_out(dest, what, context)
	}

	fn deposit_asset(
		what: AssetsInHolding,
		who: &Location,
		context: Option<&XcmContext>,
	) -> Result<(), (AssetsInHolding, XcmError)> {
		Self::note_in_before(what, who, |what| Inner::deposit_asset(what, who, context))
	}

	fn deposit_asset_with_surplus(
		what: AssetsInHolding,
		who: &Location,
		context: Option<&XcmContext>,
	) -> Result<Weight, (AssetsInHolding, XcmError)> {
		Self::note_in_before(what, who, |what| {
			Inner::deposit_asset_with_surplus(what, who, context)
		})
	}

	fn withdraw_asset(
		what: &Asset,
		who: &Location,
		maybe_context: Option<&XcmContext>,
	) -> Result<AssetsInHolding, XcmError> {
		Self::note_out_after(what, who, || Inner::withdraw_asset(what, who, maybe_context))
	}

	fn withdraw_asset_with_surplus(
		what: &Asset,
		who: &Location,
		maybe_context: Option<&XcmContext>,
	) -> Result<(AssetsInHolding, Weight), XcmError> {
		Self::note_out_after(what, who, || {
			Inner::withdraw_asset_with_surplus(what, who, maybe_context)
		})
	}

	fn internal_transfer_asset(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<Asset, XcmError> {
		Self::note_transfer_after(asset, from, to, || {
			Inner::internal_transfer_asset(asset, from, to, context)
		})
	}

	fn internal_transfer_asset_with_surplus(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<(Asset, Weight), XcmError> {
		Self::note_transfer_after(asset, from, to, || {
			Inner::internal_transfer_asset_with_surplus(asset, from, to, context)
		})
	}

	fn transfer_asset(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<Asset, XcmError> {
		Self::note_transfer_after(asset, from, to, || {
			Inner::transfer_asset(asset, from, to, context)
		})
	}

	fn transfer_asset_with_surplus(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<(Asset, Weight), XcmError> {
		Self::note_transfer_after(asset, from, to, || {
			Inner::transfer_asset_with_surplus(asset, from, to, context)
		})
	}

	fn mint_asset(what: &Asset, context: &XcmContext) -> Result<AssetsInHolding, XcmError> {
		Inner::mint_asset(what, context)
	}
}
