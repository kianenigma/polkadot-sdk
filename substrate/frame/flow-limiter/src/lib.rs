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

//! # Flow Limiter Pallet
//!
//! Limits how much value can flow through a part of the runtime per unit of time, so that a bug
//! or a bad price elsewhere can only extract a bounded amount before someone reacts.
//!
//! ## Lanes
//!
//! A lane is one direction of one flow of value, for example "minting asset X through the PSM" or
//! "withdrawing from staking". Each pallet that wants its flows limited declares a
//! `#[pallet::composite_enum]` named `FlowLane`, which can carry data such as an asset id.
//! `construct_runtime` combines them into `RuntimeFlowLane`, in the same way hold reasons are
//! combined into `RuntimeHoldReason`, and the runtime sets it as [`Config::RuntimeFlowLane`].
//!
//! A pallet opts in with an associated type and one line where the value moves:
//!
//! ```ignore
//! #[pallet::composite_enum]
//! pub enum FlowLane<T: Config> {
//! 	Mint(T::AssetId),
//! }
//!
//! // In the pallet's `Config`:
//! type FlowLimiter: FlowLimit<FlowLane<Self>, BalanceOf<Self>>;
//!
//! // In the call, before the value moves:
//! T::FlowLimiter::note(FlowLane::Mint(asset.clone()), amount)?;
//! ```
//!
//! The runtime sets `type FlowLimiter = FlowLimiter`, or `()` for no limits. This pallet
//! implements [`FlowLimit`] for any lane type that converts into [`Config::RuntimeFlowLane`], so
//! a pallet whose lane type is missing from it does not compile with this pallet as its limiter.
//!
//! ### Adding and changing lanes
//!
//! Limits are stored by the encoded lane, which starts with the index of the pallet. Adding a
//! lane, or a pallet with lanes, needs no migration as long as the existing variants keep their
//! codec index, so every `FlowLane` should set `#[codec(index = ..)]` on its variants. If the
//! encoding of an existing lane changes, by moving its pallet to another index, by reordering
//! variants or by changing the type of the data it carries, its limit is no longer found and the
//! lane is silently not limited until the limit is set again.
//!
//! ## Limits
//!
//! Each lane has its own leaky bucket, see [`LaneState`]. A [`Limit`] is a `cap` and a `window`:
//! at most `cap` can flow at once, and used capacity comes back linearly, all of it within
//! `window` blocks. Over a period of `t` blocks a lane therefore passes at most
//! `cap * (1 + t / window)`. Rounding is always against the flow, and does not add up over time.
//!
//! Amounts are in the units of whatever flows through the lane, e.g. DOT for a DOT lane. This
//! pallet never converts them into a common unit such as USD, because that would need a price,
//! e.g. from an oracle. A wrong price, whether manipulated, stale or misreported, is one of the
//! failures a limit is meant to bound: a lending market that values collateral at a wrong price
//! lends against it, and a limit counted in USD at that same price would let it through. Lanes
//! can have different amount types, as long as each converts into [`Config::Balance`].
//!
//! Only the limited direction is counted. Value flowing the other way does not give capacity
//! back.
//!
//! A lane without a limit is not limited and not tracked. [`Config::AdminOrigin`] sets and
//! removes limits with [`Pallet::set_limit`]. A cap of zero closes the lane.
//!
//! ## At the limit
//!
//! [`FlowLimit::note`] returns [`Error::LimitReached`] and changes nothing. What happens next is
//! up to the caller. A call normally fails with this error, which shows up as the system pallet's
//! `ExtrinsicFailed` event. This pallet cannot deposit its own event for it, since the failed
//! call's changes are rolled back, events included.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{pallet_prelude::*, traits::FlowLimit};
use scale_info::TypeInfo;
use sp_runtime::{
	helpers_128bit::multiply_by_rational_with_rounding,
	traits::{AtLeast32BitUnsigned, BlockNumberProvider, Zero},
	Rounding, SaturatedConversion,
};

#[cfg(test)]
mod tests;

pub use pallet::*;

const LOG_TARGET: &str = "runtime::flow-limiter";

/// The block number type of [`Config::BlockNumberProvider`].
pub type BlockNumberOf<T> =
	<<T as Config>::BlockNumberProvider as BlockNumberProvider>::BlockNumber;

/// [`Limit`] with the types of the runtime.
pub type LimitOf<T> = Limit<<T as Config>::Balance, BlockNumberOf<T>>;

/// [`LaneState`] with the types of the runtime.
pub type LaneStateOf<T> = LaneState<<T as Config>::Balance, BlockNumberOf<T>>;

/// The limit of a lane.
#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	TypeInfo,
	Clone,
	Copy,
	PartialEq,
	Eq,
	Debug,
)]
pub struct Limit<Balance, BlockNumber> {
	/// The most that can flow through the lane at once.
	pub cap: Balance,
	/// The number of blocks in which a fully used lane becomes fully available again.
	pub window: BlockNumber,
}

/// The limit of a lane and how much of it is used.
///
/// What is in use at block `now` is [`Self::noted`] minus what came back since [`Self::since`],
/// which is `cap * (now - since) / window` rounded down. [`Self::since`] only moves when the lane
/// is found empty, so this rounding happens once on the whole period and does not add up, however
/// often the lane is used.
#[derive(Encode, Decode, MaxEncodedLen, TypeInfo, Clone, Copy, PartialEq, Eq, Debug)]
pub struct LaneState<Balance, BlockNumber> {
	/// The limit of the lane.
	pub limit: Limit<Balance, BlockNumber>,
	/// Everything that was noted since [`Self::since`].
	pub noted: Balance,
	/// The block in which the lane was last found empty.
	pub since: BlockNumber,
}

impl<Balance: AtLeast32BitUnsigned + Copy, BlockNumber: AtLeast32BitUnsigned + Copy>
	LaneState<Balance, BlockNumber>
{
	/// A lane with `limit` that is empty at `now`.
	pub fn new(limit: Limit<Balance, BlockNumber>, now: BlockNumber) -> Self {
		Self { limit, noted: Zero::zero(), since: now }
	}

	/// How much of [`Limit::cap`] is in use at `now`.
	pub fn used(&self, now: BlockNumber) -> Balance {
		let elapsed = now.saturating_sub(self.since);
		// `None` is a result that does not fit in 128 bits, which is more than can be in use.
		let back = multiply_by_rational_with_rounding(
			self.limit.cap.saturated_into(),
			elapsed.saturated_into(),
			self.limit.window.saturated_into(),
			Rounding::Down,
		)
		.map_or_else(Balance::max_value, |back| back.saturated_into());
		self.noted.saturating_sub(back)
	}

	/// Note `amount` at `now`. Fails, without changing anything, if `amount` does not fit in what
	/// is left of [`Limit::cap`].
	pub fn try_note(&mut self, now: BlockNumber, amount: Balance) -> Result<(), ()> {
		let used = self.used(now);
		let new_used = used.checked_add(&amount).ok_or(())?;
		if new_used > self.limit.cap {
			return Err(());
		}

		match self.noted.checked_add(&amount) {
			Some(noted) if !used.is_zero() => self.noted = noted,
			// The lane is empty, so nothing is lost by counting from `now`. This is also the way
			// out if `noted` overflows, at the cost of one more rounding.
			_ => {
				self.noted = new_used;
				self.since = now;
			},
		}
		Ok(())
	}

	/// Replace the limit at `now`, keeping what is in use.
	pub fn set_limit(&mut self, now: BlockNumber, limit: Limit<Balance, BlockNumber>) {
		self.noted = self.used(now);
		self.since = now;
		self.limit = limit;
	}
}

#[frame_support::pallet]
pub mod pallet {
	use super::*;
	use frame_system::pallet_prelude::*;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config<RuntimeEvent: From<Event<Self>>> {
		/// All the lanes of the runtime. Every lane type used with this pallet must convert into
		/// it.
		type RuntimeFlowLane: Parameter + Member + MaxEncodedLen;

		/// The amount that flows through a lane. Every amount type used with this pallet must
		/// convert into it, so this should be the widest balance type of the runtime.
		type Balance: Parameter + Member + AtLeast32BitUnsigned + Copy + MaxEncodedLen;

		/// Provides the block number that [`Limit::window`] is measured in.
		///
		/// On a parachain this should be the relay chain block number, which the parachain can
		/// neither stall nor speed up.
		type BlockNumberProvider: BlockNumberProvider;

		/// The origin that can set and remove limits.
		type AdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;
	}

	/// The lanes that have a limit.
	#[pallet::storage]
	pub type Lanes<T: Config> = StorageMap<_, Blake2_128Concat, T::RuntimeFlowLane, LaneStateOf<T>>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// The limit of a lane was set, or removed if `limit` is `None`.
		LimitSet { lane: T::RuntimeFlowLane, limit: Option<LimitOf<T>> },
	}

	#[pallet::error]
	pub enum Error<T> {
		/// The amount does not fit in what is left of the lane's limit.
		LimitReached,
		/// The window of a limit cannot be zero.
		ZeroWindow,
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Set the limit of `lane`, or remove it with `None`.
		///
		/// Setting a new limit on a lane keeps what is already used of it.
		#[pallet::call_index(0)]
		#[pallet::weight(T::DbWeight::get().reads_writes(1, 1))]
		pub fn set_limit(
			origin: OriginFor<T>,
			lane: Box<T::RuntimeFlowLane>,
			limit: Option<LimitOf<T>>,
		) -> DispatchResult {
			T::AdminOrigin::ensure_origin(origin)?;

			match limit {
				Some(limit) => {
					ensure!(!limit.window.is_zero(), Error::<T>::ZeroWindow);
					let now = T::BlockNumberProvider::current_block_number();
					let state = match Lanes::<T>::get(&*lane) {
						Some(mut state) => {
							state.set_limit(now, limit);
							state
						},
						None => LaneState::new(limit, now),
					};
					Lanes::<T>::insert(&*lane, state);
				},
				None => Lanes::<T>::remove(&*lane),
			}

			Self::deposit_event(Event::LimitSet { lane: *lane, limit });
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Note that `amount` is about to flow through `lane`, see [`FlowLimit::note`].
		pub fn do_note(lane: T::RuntimeFlowLane, amount: T::Balance) -> DispatchResult {
			let Some(mut state) = Lanes::<T>::get(&lane) else {
				// Whoever calls this expects the lane to be limited, so a missing limit is most
				// likely a configuration mistake.
				log::warn!(target: LOG_TARGET, "No limit set for lane {lane:?}, {amount:?} not limited");
				return Ok(());
			};

			state
				.try_note(T::BlockNumberProvider::current_block_number(), amount)
				.map_err(|()| Error::<T>::LimitReached)?;

			Lanes::<T>::insert(&lane, state);
			Ok(())
		}
	}
}

impl<T: Config, Lane: Into<T::RuntimeFlowLane>, Amount: Into<T::Balance>> FlowLimit<Lane, Amount>
	for Pallet<T>
{
	fn note(lane: Lane, amount: Amount) -> DispatchResult {
		Self::do_note(lane.into(), amount.into())
	}
}
