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

//! Limits how much other chains can release from their reserves here per unit of time.
//!
//! [`FlowLimitedTransactor`] notes every withdrawal from the account of a reserve holder with a
//! [`FlowLimit`]. A message that goes over the limit is not failed, since the sending chain has
//! already burned its side and the funds would be stranded. [`ParkOnFlowLimit`] rolls the whole
//! message back and leaves it in the queue as overweight, so anyone can execute it again once the
//! lane has room.
//!
//! ## Transactional context
//!
//! A note is a storage write, so it must be rolled back together with the move it notes:
//!
//! - Within a message, the executor must run instructions through a real
//!   `Config::TransactionalProcessor` such as [`crate::FrameTransactionalProcessor`]. With `()`, a
//!   note followed by a failure in the same instruction would stay, and count value that did not
//!   move.
//! - A parked message relies on the message queue rolling back everything it did. The queue runs
//!   each message in a storage transaction and rolls it back on an error.
//! - A local `pallet-xcm` execution fails the extrinsic if the message is incomplete, which rolls
//!   back the whole call.
//!
//! A note in an instruction that succeeded stays even if a later instruction fails. That is
//! intended: the assets did leave the account, into the message's holding, and are trapped there.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use core::marker::PhantomData;
use frame_support::traits::{Contains, FlowLimit, ProcessMessage, ProcessMessageError};
use scale_info::TypeInfo;
use sp_weights::{Weight, WeightMeter};
use xcm::prelude::*;
use xcm_executor::{traits::TransactAsset, AssetsInHolding};

const LOG_TARGET: &str = "xcm::flow-limit";

// Set by `FlowLimitedTransactor` when it refuses an asset, read by `ParkOnFlowLimit`.
//
// The processor cannot tell from the outcome why a message failed: the executor turns the refusal
// into an ordinary `Incomplete` outcome, and `ProcessXcmMessage` reports any `Incomplete` as
// `Ok(false)`. Storage would not do either, since the executor rolls back the failed instruction,
// a flag in storage included. An `environmental!` value is plain memory, scoped to one call of
// `ParkOnFlowLimit::process_message`, so it survives the rollback and cannot leak into the next
// message.
environmental::environmental!(limit_reached: bool);

/// The lane of [`FlowLimitedTransactor`]: `asset` released from the account of `holder`, in units
/// of `asset`.
///
/// Limits are stored by the encoded lane, so the fields are of a fixed XCM version and not of the
/// latest one. A new XCM version then fails to compile here, instead of silently changing the
/// encoding of every lane that has a limit.
#[derive(
	Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo, Clone, PartialEq, Eq, Debug,
)]
pub struct ReserveReleaseLane {
	/// The asset that is released.
	pub asset: xcm::v5::AssetId,
	/// The location whose account the asset is released from.
	pub holder: xcm::v5::Location,
}

/// Wraps the asset transactor `Inner` and notes with `Limiter` every fungible asset that is
/// withdrawn or transferred out of the account of a location in `ReserveHolders`.
///
/// `ReserveHolders` should contain the locations whose accounts hold the reserves of other chains,
/// and not the accounts of users. Assets of all other locations pass through unchanged.
///
/// `Lane` is the lane type that `Limiter` takes, made from a [`ReserveReleaseLane`].
pub struct FlowLimitedTransactor<Inner, Limiter, ReserveHolders, Lane = ReserveReleaseLane>(
	PhantomData<(Inner, Limiter, ReserveHolders, Lane)>,
);

impl<
		Inner,
		Limiter: FlowLimit<Lane, u128>,
		ReserveHolders: Contains<Location>,
		Lane: From<ReserveReleaseLane>,
	> FlowLimitedTransactor<Inner, Limiter, ReserveHolders, Lane>
{
	fn note(what: &Asset, holder: &Location) -> XcmResult {
		let Fungible(amount) = what.fun else { return Ok(()) };
		if !ReserveHolders::contains(holder) {
			return Ok(());
		}

		let lane = ReserveReleaseLane { asset: what.id.clone(), holder: holder.clone() };
		Limiter::note(lane.into(), amount).map_err(|error| {
			tracing::debug!(target: LOG_TARGET, ?what, ?holder, ?error, "Reserve release refused");
			limit_reached::with(|reached| *reached = true);
			XcmError::FailedToTransactAsset("flow limit reached")
		})
	}
}

impl<
		Inner: TransactAsset,
		Limiter: FlowLimit<Lane, u128>,
		ReserveHolders: Contains<Location>,
		Lane: From<ReserveReleaseLane>,
	> TransactAsset for FlowLimitedTransactor<Inner, Limiter, ReserveHolders, Lane>
{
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
		Inner::deposit_asset(what, who, context)
	}

	fn deposit_asset_with_surplus(
		what: AssetsInHolding,
		who: &Location,
		context: Option<&XcmContext>,
	) -> Result<Weight, (AssetsInHolding, XcmError)> {
		Inner::deposit_asset_with_surplus(what, who, context)
	}

	fn withdraw_asset(
		what: &Asset,
		who: &Location,
		maybe_context: Option<&XcmContext>,
	) -> Result<AssetsInHolding, XcmError> {
		Self::note(what, who)?;
		Inner::withdraw_asset(what, who, maybe_context)
	}

	fn withdraw_asset_with_surplus(
		what: &Asset,
		who: &Location,
		maybe_context: Option<&XcmContext>,
	) -> Result<(AssetsInHolding, Weight), XcmError> {
		Self::note(what, who)?;
		Inner::withdraw_asset_with_surplus(what, who, maybe_context)
	}

	fn internal_transfer_asset(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<Asset, XcmError> {
		Self::note(asset, from)?;
		Inner::internal_transfer_asset(asset, from, to, context)
	}

	fn internal_transfer_asset_with_surplus(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<(Asset, Weight), XcmError> {
		Self::note(asset, from)?;
		Inner::internal_transfer_asset_with_surplus(asset, from, to, context)
	}

	fn transfer_asset(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<Asset, XcmError> {
		Self::note(asset, from)?;
		Inner::transfer_asset(asset, from, to, context)
	}

	fn transfer_asset_with_surplus(
		asset: &Asset,
		from: &Location,
		to: &Location,
		context: &XcmContext,
	) -> Result<(Asset, Weight), XcmError> {
		Self::note(asset, from)?;
		Inner::transfer_asset_with_surplus(asset, from, to, context)
	}

	fn mint_asset(what: &Asset, context: &XcmContext) -> Result<AssetsInHolding, XcmError> {
		Inner::mint_asset(what, context)
	}
}

/// Wraps the message processor `Inner` and parks any message during which
/// [`FlowLimitedTransactor`] refused an asset.
///
/// A parked message is reported as [`ProcessMessageError::Overweight`] with the maximum weight.
/// The message queue then rolls back everything the message did, keeps it, and moves on to the
/// next message. Anyone can execute the parked message later as an overweight message.
pub struct ParkOnFlowLimit<Inner>(PhantomData<Inner>);

impl<Inner: ProcessMessage> ProcessMessage for ParkOnFlowLimit<Inner> {
	type Origin = Inner::Origin;

	fn process_message(
		message: &[u8],
		origin: Self::Origin,
		meter: &mut WeightMeter,
		id: &mut [u8; 32],
	) -> Result<bool, ProcessMessageError> {
		let mut reached = false;
		let result = limit_reached::using(&mut reached, || {
			Inner::process_message(message, origin, meter, id)
		});

		if reached {
			tracing::debug!(target: LOG_TARGET, ?id, "Message parked, a flow limit was reached");
			return Err(ProcessMessageError::Overweight(Weight::MAX));
		}
		result
	}
}
