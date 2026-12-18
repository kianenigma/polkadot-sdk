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
//! "withdrawing from staking". Each pallet that wants its flows limited declares its own lane
//! type, which can carry data such as an asset id. The runtime combines them into one
//! [`Config::Lane`] type, in the same way hold reasons are combined into one runtime hold reason.
//! `#[pallet::composite_enum]` only supports variants without fields, so the runtime writes this
//! type and its `From` impls by hand.
//!
//! A pallet opts in with an associated type and one line where the value moves:
//!
//! ```ignore
//! // In the pallet's `Config`:
//! type FlowLimiter: FlowLimit<FlowLane<Self::AssetId>, BalanceOf<Self>>;
//!
//! // In the call, before the value moves:
//! T::FlowLimiter::note(FlowLane::Mint(asset.clone()), amount)?;
//! ```
//!
//! The runtime sets `type FlowLimiter = FlowLimiter`, or `()` for no limits. This pallet
//! implements [`FlowLimit`] for any lane type that converts into [`Config::Lane`].
//!
//! ## Limits
//!
//! Each lane has its own leaky bucket, see [`LaneState`]. A [`Limit`] is a `cap` and a `window`:
//! at most `cap` can flow at once, and used capacity comes back linearly, all of it within
//! `window` blocks. Over a period of `t` blocks a lane therefore passes at most
//! `cap * (1 + t / window)`.
//!
//! Amounts are in the units of whatever flows through the lane. This pallet never converts
//! between lanes and never reads a price, so that it keeps working when a price is wrong.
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
	traits::{AtLeast32BitUnsigned, BlockNumberProvider, CheckedAdd},
	Perbill,
};

pub use pallet::*;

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
#[derive(Encode, Decode, MaxEncodedLen, TypeInfo, Clone, Copy, PartialEq, Eq, Debug)]
pub struct LaneState<Balance, BlockNumber> {
	/// The limit of the lane.
	pub limit: Limit<Balance, BlockNumber>,
	/// How much of [`Limit::cap`] was used as of [`Self::updated`].
	pub used: Balance,
	/// The block in which [`Self::used`] was last updated.
	pub updated: BlockNumber,
}

impl<Balance: AtLeast32BitUnsigned + Copy, BlockNumber: AtLeast32BitUnsigned + Copy>
	LaneState<Balance, BlockNumber>
{
	/// Give back the capacity that became available between [`Self::updated`] and `now`.
	///
	/// Rounds down, so a lane never gets more capacity back than it should.
	fn leak(&mut self, now: BlockNumber) {
		let elapsed = now.saturating_sub(self.updated);
		let leaked = if elapsed >= self.limit.window {
			self.used
		} else {
			Perbill::from_rational(elapsed, self.limit.window).mul_floor(self.limit.cap)
		};
		self.used = self.used.saturating_sub(leaked);
		self.updated = now;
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
		/// Identifies a lane. Every lane type used with this pallet must convert into it.
		type Lane: Parameter + Member + MaxEncodedLen;

		/// The amount that flows through a lane. Every amount type used with this pallet must
		/// convert into it.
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
	pub type Lanes<T: Config> = StorageMap<_, Blake2_128Concat, T::Lane, LaneStateOf<T>>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// The limit of a lane was set, or removed if `limit` is `None`.
		LimitSet { lane: T::Lane, limit: Option<LimitOf<T>> },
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
			lane: Box<T::Lane>,
			limit: Option<LimitOf<T>>,
		) -> DispatchResult {
			T::AdminOrigin::ensure_origin(origin)?;

			match limit {
				Some(limit) => {
					ensure!(!limit.window.is_zero(), Error::<T>::ZeroWindow);
					let now = T::BlockNumberProvider::current_block_number();
					Lanes::<T>::mutate(&*lane, |state| match state {
						Some(state) => {
							// Settle what leaked under the old limit before the new one applies.
							state.leak(now);
							state.limit = limit;
						},
						None => {
							*state = Some(LaneState { limit, used: Zero::zero(), updated: now })
						},
					});
				},
				None => Lanes::<T>::remove(&*lane),
			}

			Self::deposit_event(Event::LimitSet { lane: *lane, limit });
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Note that `amount` is about to flow through `lane`, see [`FlowLimit::note`].
		pub fn do_note(lane: T::Lane, amount: T::Balance) -> DispatchResult {
			let Some(mut state) = Lanes::<T>::get(&lane) else { return Ok(()) };

			state.leak(T::BlockNumberProvider::current_block_number());
			state.used = state
				.used
				.checked_add(&amount)
				.filter(|used| *used <= state.limit.cap)
				.ok_or(Error::<T>::LimitReached)?;

			Lanes::<T>::insert(&lane, state);
			Ok(())
		}
	}
}

impl<T: Config, Lane: Into<T::Lane>, Amount: Into<T::Balance>> FlowLimit<Lane, Amount>
	for Pallet<T>
{
	fn note(lane: Lane, amount: Amount) -> DispatchResult {
		Self::do_note(lane.into(), amount.into())
	}
}
