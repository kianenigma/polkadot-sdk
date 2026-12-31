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
//! A pallet opts in with an associated type and one line at the end of the call that moves the
//! value:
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
//! // In the call, last, after every check and after the value has moved:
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
//! A lane's [`LaneLimit`] is one or more windows and a [`Mode`]. Each window is a [`Limit`], a
//! `cap` and a `window`: at most `cap` can flow at once, and used capacity comes back linearly,
//! all of it within `window` blocks. Over a period of `t` blocks a window therefore passes at most
//! `cap * (1 + t / window)`. Rounding is always against the flow, and does not add up over time,
//! see [`WindowState`].
//!
//! A single [`FlowLimit::note`] checks every window of the lane, and passes only if the amount fits
//! in all of them. So "at most 10k a day, 50k a week and 150k a month" is one lane with three
//! windows, and the pallet that moves the value calls `note` once. A window that can never refuse
//! anything another window lets through is rejected, see [`LaneLimit::validate`].
//!
//! One window over time. Each `|` is a note, which adds to what is in use. Each `\` is capacity
//! coming back, `cap / window` per block, until the window is empty:
//!
//! ```text
//!  in use
//!   cap  - - - - - - - - - - - - - - - - - - -   a note that would go above `cap` is refused
//!               |\
//!               | \
//!          |\   |  \          |\
//!          | \  |   \         | \
//!          |  \ |    \        |  \
//!          |   \|     \       |   \
//!    0 ____|           \______|    \_____  blocks ->
//!          A    B             C
//!
//!  A: a note on an empty window.  B: a note on top of what is still in use.
//! ```
//!
//! What a single note does, for example a PSM mint with a limit of 10k a day, 50k a week and 150k
//! a month, and 6k, 20k and 90k of each used, respectively:
//!
//! ```text
//!  Psm::mint(3k dotUSD)
//!    |
//!    |  T::FlowLimiter::note(FlowLane::Mint(dotUSD), 3k)
//!    v
//!  Lanes[Psm(Mint(dotUSD))]            mode: Breaker { trip_at: 80% }, not tripped
//!    +--------+-------+--------+------------------+
//!    | window |  cap  | in use | after the note   |
//!    +--------+-------+--------+------------------+
//!    | day    |   10k |     6k |   9k  fits       |
//!    | week   |   50k |    20k |  23k  fits       |
//!    | month  |  150k |    90k |  93k  fits       |
//!    +--------+-------+--------+------------------+
//!    |
//!    +-- tripped, or over the cap in any window?
//!    |     yes: refuse with an error, change nothing; the mint fails
//!    |     no:  add 3k to every window; the mint goes ahead
//!    |
//!    +-- a breaker, and some window now at 80% of its cap or more?  (day: 9k >= 8k)
//!          yes: trip, and refuse every later note until it is reset
//! ```
//!
//! What a lane does when it fills up depends on its [`Mode`]:
//!
//! - [`Mode::Leaky`]: it refuses what does not fit, and recovers on its own as capacity comes back.
//! - [`Mode::Breaker`]: the same, and once a note fills any window to a set share of its cap, the
//!   lane trips and refuses everything until [`Config::ResetOrigin`] resets it with
//!   [`Pallet::reset`]. Only notes that went through can trip it, see [`Mode::Breaker`].
//!
//! ```text
//!  Leaky:    fits -> passes     too much -> refused     recovers on its own
//!
//!  Breaker:  fits -> passes  --(a window reaches trip_at)-->  tripped: everything refused
//!              ^                                                   |
//!              +---------------- ResetOrigin: reset(lane) ---------+
//! ```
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
//! A lane without a limit is not limited and not tracked.
//! [`Config::AdminOrigin`] sets and removes limits with [`Pallet::set_limit`]. A cap of zero closes
//! the lane.
//!
//! ## At the limit
//!
//! [`FlowLimit::note`] returns [`Error::LimitReached`] or [`Error::Tripped`] and changes nothing.
//! What happens next is up to the caller. A call normally fails with this error, which shows up as
//! the system pallet's `ExtrinsicFailed` event. This pallet cannot deposit its own event for it,
//! since the failed call's changes are rolled back, events included, so it logs a warning instead.
//! A lane that trips does so on a note that went through, so [`Event::Tripped`] is kept.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use frame_support::{pallet_prelude::*, traits::FlowLimit};
use sp_runtime::traits::{AtLeast32BitUnsigned, BlockNumberProvider};

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;
mod types;

pub use types::{InvalidLimit, LaneLimit, LaneState, Limit, Mode, Refused, WindowState};

pub use pallet::*;

const LOG_TARGET: &str = "runtime::flow-limiter";

/// The block number type of [`Config::BlockNumberProvider`].
pub type BlockNumberOf<T> =
	<<T as Config>::BlockNumberProvider as BlockNumberProvider>::BlockNumber;

/// [`LaneLimit`] with the types of the runtime.
pub type LaneLimitOf<T> =
	LaneLimit<<T as Config>::Balance, BlockNumberOf<T>, <T as Config>::MaxWindows>;

/// [`LaneState`] with the types of the runtime.
pub type LaneStateOf<T> =
	LaneState<<T as Config>::Balance, BlockNumberOf<T>, <T as Config>::MaxWindows>;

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

		/// The most windows a lane's limit can have.
		#[pallet::constant]
		type MaxWindows: Get<u32>;

		/// The origin that can set and remove limits.
		type AdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// The origin that can reset a lane, which untrips it, see [`Mode::Breaker`].
		type ResetOrigin: EnsureOrigin<Self::RuntimeOrigin>;
	}

	/// The lanes that have a limit.
	#[pallet::storage]
	pub type Lanes<T: Config> = StorageMap<_, Blake2_128Concat, T::RuntimeFlowLane, LaneStateOf<T>>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// The limit of a lane was set, or removed if `limit` is `None`.
		LimitSet { lane: T::RuntimeFlowLane, limit: Option<LaneLimitOf<T>> },
		/// A note filled a window of a [`Mode::Breaker`] lane, which now refuses everything.
		Tripped { lane: T::RuntimeFlowLane },
		/// A lane was reset: it is no longer tripped, and every window is empty.
		Reset { lane: T::RuntimeFlowLane },
	}

	#[pallet::error]
	pub enum Error<T> {
		/// The amount does not fit in what is left of a window of the lane.
		LimitReached,
		/// The lane is tripped and refuses everything until it is reset.
		Tripped,
		/// A limit needs at least one window.
		NoWindows,
		/// The window of a limit cannot be zero.
		ZeroWindow,
		/// A window of the limit can never refuse anything that another window lets through.
		RedundantWindow,
		/// The lane has no limit.
		NoLimit,
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Set the limit of `lane`, or remove it with `None`.
		///
		/// A window of the same length as one of the old limit keeps what is in use of it, and
		/// whether the lane is tripped is kept.
		#[pallet::call_index(0)]
		#[pallet::weight(T::DbWeight::get().reads_writes(1, 1))]
		pub fn set_limit(
			origin: OriginFor<T>,
			lane: Box<T::RuntimeFlowLane>,
			limit: Option<LaneLimitOf<T>>,
		) -> DispatchResult {
			T::AdminOrigin::ensure_origin(origin)?;

			let Some(limit) = limit else {
				Lanes::<T>::remove(&*lane);
				Self::deposit_event(Event::LimitSet { lane: *lane, limit: None });
				return Ok(());
			};

			limit.validate().map_err(|invalid| match invalid {
				InvalidLimit::NoWindows => Error::<T>::NoWindows,
				InvalidLimit::ZeroWindow => Error::<T>::ZeroWindow,
				InvalidLimit::RedundantWindow => Error::<T>::RedundantWindow,
			})?;
			let now = T::BlockNumberProvider::current_block_number();
			let new_lane_state = match Lanes::<T>::get(&*lane) {
				Some(mut lane_state) => {
					lane_state.set_limit(now, limit.clone());
					lane_state
				},
				None => LaneState::new(limit.clone(), now),
			};
			Lanes::<T>::insert(&*lane, new_lane_state);

			Self::deposit_event(Event::LimitSet { lane: *lane, limit: Some(limit) });
			Ok(())
		}

		/// Reset `lane`: untrip it and empty every window.
		#[pallet::call_index(1)]
		#[pallet::weight(T::DbWeight::get().reads_writes(1, 1))]
		pub fn reset(origin: OriginFor<T>, lane: Box<T::RuntimeFlowLane>) -> DispatchResult {
			T::ResetOrigin::ensure_origin(origin)?;

			let mut lane_state = Lanes::<T>::get(&*lane).ok_or(Error::<T>::NoLimit)?;
			lane_state.reset(T::BlockNumberProvider::current_block_number());
			Lanes::<T>::insert(&*lane, lane_state);

			Self::deposit_event(Event::Reset { lane: *lane });
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Note that `amount` flows through `lane`, see [`FlowLimit::note`].
		pub fn do_note(lane: T::RuntimeFlowLane, amount: T::Balance) -> DispatchResult {
			let Some(mut lane_state) = Lanes::<T>::get(&lane) else { return Ok(()) };

			let tripped = lane_state
				.try_note(T::BlockNumberProvider::current_block_number(), amount)
				.map_err(|refused| {
					// The caller fails and rolls back, so this log is the only trace here.
					log::warn!(target: LOG_TARGET, "{amount:?} refused on lane {lane:?}: {refused:?}");
					match refused {
						Refused::LimitReached => Error::<T>::LimitReached,
						Refused::Tripped => Error::<T>::Tripped,
					}
				})?;

			Lanes::<T>::insert(&lane, lane_state);
			if tripped {
				Self::deposit_event(Event::Tripped { lane });
			}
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
