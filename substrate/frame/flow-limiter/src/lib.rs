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
//! // In the call, last, after every check and after the value has moved. If the value is not the
//! // caller's, use `note_on_behalf` instead:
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
//!    |     yes: refuse with an error, change nothing; the mint fails, then a breaker trips
//!    |     no:  add 3k to every window; the mint goes ahead
//!    |
//!    +-- a breaker, and some window now at 80% of its cap or more?  (day: 9k >= 8k)
//!          yes: trip, and refuse every later note until it is reset
//! ```
//!
//! What a lane does when it fills up depends on its [`Mode`]:
//!
//! - [`Mode::Leaky`]: it refuses what does not fit, and recovers on its own as capacity comes back.
//! - [`Mode::Breaker`]: the same, and once a note fills any window to a set share of its cap, or is
//!   refused because it does not fit, the lane trips and refuses everything until
//!   [`Config::ResetOrigin`] resets it with [`Pallet::reset`].
//!
//! ```text
//!  Leaky:    fits -> passes     too much -> refused     recovers on its own
//!
//!  Breaker:  fits -> passes  --(a window reaches trip_at)-->  tripped: everything refused
//!            too much -> refused  -------------------------->      |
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
//! ### Stopping a lane on purpose
//!
//! Anyone who can fill a lane, or can move more at once than what is left of it, can stop it for
//! everyone. This is accepted: nothing more flows, and a reset undoes it. It is why resetting has
//! its own origin, which can be easier to reach than the one that changes limits.
//!
//! It is also cheap. Only one direction is counted, so the same funds count again each time they go
//! around, for example by minting and redeeming, or by withdrawing and depositing in an XCM
//! program. Someone with a small part of the cap can fill a lane in a few extrinsics, for their
//! fees. Funds that are only borrowed within the extrinsic count too, even if the loan is undone
//! when the note is refused. A cap is a bound on what can be lost, and not on how much one must own
//! to reach it.
//!
//! What a caller cannot do is stop a lane with someone else's funds, as long as pallets use
//! [`FlowLimit::note_on_behalf`] where that is possible. It never trips a lane, and neither do the
//! refusals of an extrinsic or a message that used it. But what it lets through counts, and can
//! bring the lane close to that.
//!
//! This pallet takes whoever acts for an account as its owner. That includes the last signatory of
//! a multisig, whoever executes an announced proxy call, and anyone who can ask a contract to move
//! its own funds. If they trip a lane with that and roll it back, they can do it again.
//!
//! ## At the limit
//!
//! [`FlowLimit::note`] returns [`Error::LimitReached`] or [`Error::Tripped`] and changes nothing.
//! What happens next is up to the caller. A call normally fails with this error, which shows up as
//! the system pallet's `ExtrinsicFailed` event. This pallet cannot deposit its own event for it,
//! since the failed call's changes are rolled back, events included, so it logs a warning instead.
//!
//! ### Tripping on a refused note
//!
//! For the same reason, a refused note cannot trip its breaker lane from within the call. The lane
//! is kept in memory instead, which is not rolled back, and is tripped once the rollback is over,
//! by one of:
//!
//! - [`TripOnRefusal`], a transaction extension, for everything that runs in an extrinsic. **The
//!   runtime must add it to its transaction extensions.**
//! - [`ParkRefused`], a wrapper of the message processor, for messages from other chains.
//!
//! Neither trips a lane if value of someone else was noted in the same extrinsic or message, as
//! that may be why there was a refusal, see [`TripOnRefusal`].
//!
//! A refused note anywhere else, such as in a call dispatched by a scheduler, stops the flow but
//! does not trip the lane.
//!
//! ### Messages from other chains
//!
//! [`ParkRefused`] keeps a message that went over a limit, instead of failing it:
//!
//! ```text
//!  message queue --> processed
//!        ^    |
//!        |    +----> a note is refused: rolled back, breaker lanes trip, kept in `Parked`
//!        |                                                                      |
//!        +----------------------- ResetOrigin: release(message_origin) ---------+
//! ```
//!
//! This is so for leaky lanes too: they take more by themselves, but a message that they refused
//! waits to be released.
//!
//! A release is for all parked messages of a chain. They are processed like any other, and parked
//! again if they still do not fit. By then, others that the chain sent later may have been
//! processed. Only [`Config::ResetOrigin`] can release, for the same reason that it resets: a
//! parked message is worth a look, and one that is above the cap trips its lane every time.
//! [`Config::AdminOrigin`] can [`Pallet::discard`] a message that should never be processed.
//!
//! ### After a trip
//!
//! 1. Find out what filled the lane. [`Event::Tripped`] is in the same extrinsic, or in the same
//!    block as the [`Event::MessageParked`] that names the lane. Watch for the latter too: a
//!    message can be parked without a trip.
//! 2. [`Pallet::reset`] the lane, or change its limit first with [`Pallet::set_limit`].
//! 3. [`Pallet::release`] the messages in [`Parked`], chain by chain. They go back to their queue
//!    little by little. Do this before a runtime upgrade that drops support for the format they are
//!    in, such as an old version of XCM, or that lowers how long a message in the queue can be.
//!
//! If a parked message moves more than the cap by itself, it trips its lane again each time it is
//! released, and those that were parked after it are parked again. Only [`Config::AdminOrigin`] can
//! solve this: [`Pallet::discard`] it, or raise the cap. A discard is best done together with the
//! release that follows, since every release gives the message a new index.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::{boxed::Box, vec::Vec};
use frame_support::{
	pallet_prelude::*,
	traits::{Defensive, EnqueueMessage, FlowLimit, QueueFootprintQuery},
	weights::WeightMeter,
};
use sp_runtime::{
	traits::{AtLeast32BitUnsigned, BlockNumberProvider, Zero},
	Saturating,
};

mod extension;
#[cfg(test)]
mod mock;
mod parking;
mod refusals;
#[cfg(test)]
mod tests;
mod types;

pub use extension::TripOnRefusal;
pub use parking::ParkRefused;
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

/// The longest message that [`Config::MessageQueue`] can hold.
pub type MaxMessageLenOf<T> =
	<<T as Config>::MessageQueue as EnqueueMessage<<T as Config>::MessageOrigin>>::MaxMessageLen;

/// The most chains whose released messages are not all back in the queue yet.
pub const MAX_RELEASED: u32 = 128;

/// What a message counts towards [`Config::MaxParkedBytes`] at least. Bounds the number of
/// messages.
pub const MIN_COUNTED_BYTES: u32 = 1024;

/// The parked messages of an origin that wait to be released.
#[derive(Encode, Decode, MaxEncodedLen, TypeInfo, Default, Clone, PartialEq, Eq, Debug)]
pub struct ParkedInfo {
	/// How many there are.
	pub count: u32,
	/// What they count towards [`Config::MaxParkedBytes`] together.
	pub bytes: u32,
	/// The messages from this index on wait. Those before it were released. If some of them are
	/// not back in the queue yet, their range in [`Released`] ends here.
	pub first_index: u32,
	/// The index that the next one gets.
	pub next_index: u32,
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

		/// The most windows a lane's limit can have.
		#[pallet::constant]
		type MaxWindows: Get<u32>;

		/// The origin that can set and remove limits.
		type AdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// The origin that can reset a lane, which untrips it, see [`Mode::Breaker`], and release
		/// parked messages, see [`ParkRefused`].
		///
		/// It should not only be reachable through a message from another chain. The queue of that
		/// chain can be stopped, see [`Config::MaxParkedBytes`], and the message would wait in it.
		type ResetOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Where a message from another chain comes from. `()` without [`ParkRefused`].
		type MessageOrigin: Parameter + MaxEncodedLen;

		/// The queue that released messages go back to. `()` without [`ParkRefused`].
		type MessageQueue: EnqueueMessage<Self::MessageOrigin>
			+ QueueFootprintQuery<Self::MessageOrigin>;

		/// How many bytes of messages of one origin can wait to be released. Each counts as at
		/// least [`MIN_COUNTED_BYTES`].
		///
		/// The queue of the origin stops when the next message would not fit, until they are
		/// released. That makes room at once, whether or not they are back in the queue yet.
		/// Nothing is lost then, but all of its messages wait, including any that would release
		/// others. So this should be more than anyone can fill at a low cost. It is also the
		/// storage that they can take, on top of what is released and not back in the queue yet.
		#[pallet::constant]
		type MaxParkedBytes: Get<u32>;
	}

	/// The lanes that have a limit.
	#[pallet::storage]
	pub type Lanes<T: Config> = StorageMap<_, Blake2_128Concat, T::RuntimeFlowLane, LaneStateOf<T>>;

	/// The messages that went over a limit, see [`ParkRefused`]. They are here until they are back
	/// in the queue, some time after they were released.
	#[pallet::storage]
	pub type Parked<T: Config> = StorageDoubleMap<
		_,
		Blake2_128Concat,
		T::MessageOrigin,
		Twox64Concat,
		u32,
		BoundedVec<u8, MaxMessageLenOf<T>>,
	>;

	/// What waits in [`Parked`] to be released, per origin.
	#[pallet::storage]
	pub type ParkedInfoOf<T: Config> =
		StorageMap<_, Blake2_128Concat, T::MessageOrigin, ParkedInfo, ValueQuery>;

	/// The messages in [`Parked`] that were released and are not back in the queue yet: per origin,
	/// the index of the next one, and the index after the last one.
	#[pallet::storage]
	pub type Released<T: Config> = StorageValue<
		_,
		BoundedVec<(T::MessageOrigin, u32, u32), ConstU32<MAX_RELEASED>>,
		ValueQuery,
	>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// The limit of a lane was set, or removed if `limit` is `None`.
		LimitSet { lane: T::RuntimeFlowLane, limit: Option<LaneLimitOf<T>> },
		/// A note filled a window of a [`Mode::Breaker`] lane to its trip point, or was refused
		/// because it did not fit. The lane now refuses everything.
		Tripped { lane: T::RuntimeFlowLane },
		/// A lane was reset: it is no longer tripped, and every window is empty.
		Reset { lane: T::RuntimeFlowLane },
		/// A message went over a limit. It was rolled back and is kept under `index`. `id` is what
		/// its processor calls it. The queue reports it as processed without success.
		MessageParked {
			message_origin: T::MessageOrigin,
			index: u32,
			id: [u8; 32],
			/// The lanes that refused it. Breakers among them are now tripped, unless value of
			/// someone else was noted too, see [`TripOnRefusal`].
			lanes: Vec<T::RuntimeFlowLane>,
		},
		/// The `count` parked messages of an origin were released, and go back to the queue.
		MessagesReleased { message_origin: T::MessageOrigin, count: u32 },
		/// A parked message was removed for good.
		MessageDiscarded { message_origin: T::MessageOrigin, index: u32 },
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
		/// There is no such parked message.
		NotParked,
		/// The released messages of too many origins are not back in the queue yet, see
		/// [`MAX_RELEASED`].
		TooManyReleased,
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		/// Put released messages back in the queue.
		fn on_poll(_: BlockNumberFor<T>, meter: &mut WeightMeter) {
			// At most a quarter of what is left, so that many of them do not crowd out extrinsics.
			let mut share = WeightMeter::with_limit(meter.remaining() / 4);
			Self::enqueue_released(&mut share);
			meter.consume(share.consumed());
		}

		fn integrity_test() {
			let longest = MaxMessageLenOf::<T>::get();
			assert!(
				longest == 0 || T::MaxParkedBytes::get() >= longest.max(MIN_COUNTED_BYTES),
				"a message that can never be parked would stop its queue forever"
			);
		}

		#[cfg(feature = "try-runtime")]
		fn try_state(_: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
			for (message_origin, info) in ParkedInfoOf::<T>::iter() {
				let (waiting, released): (Vec<_>, Vec<_>) =
					Parked::<T>::iter_prefix(&message_origin)
						.partition(|(index, _)| *index >= info.first_index);

				let bytes = waiting.iter().map(|(_, message)| Self::counted_bytes(message)).sum();
				ensure!(
					(waiting.len() as u32, bytes) == (info.count, info.bytes),
					"`ParkedInfo` is wrong"
				);
				ensure!(
					waiting.iter().all(|(index, _)| *index < info.next_index),
					"the next index is taken"
				);

				let range = Released::<T>::get().into_iter().find(|(o, ..)| *o == message_origin);
				let (next, end) = range.map_or((0, 0), |(_, next, end)| (next, end));
				ensure!(
					released.iter().all(|(index, _)| (next..end).contains(index)),
					"a released message will never go back"
				);
			}
			Ok(())
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Set the limit of `lane`, or remove it with `None`.
		///
		/// A window of the same length as one of the old limit keeps what is in use of it. If that
		/// is more than the new cap, nothing fits until enough of it came back. A tripped lane
		/// stays tripped, unless it becomes a leaky one.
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

		/// Let all parked messages of an origin go back to the queue, to be processed like any
		/// other.
		///
		/// Reset their lanes first, if they are tripped. Otherwise the messages are parked again.
		/// This only marks them, and makes room for others: they go back over the next blocks, as
		/// far as there is weight for it and while their queue is not long. [`Released`] shows
		/// what still has to. It cannot be undone, but a message that is not back yet can still
		/// be discarded.
		#[pallet::call_index(2)]
		#[pallet::weight(T::DbWeight::get().reads_writes(2, 2))]
		pub fn release(
			origin: OriginFor<T>,
			message_origin: Box<T::MessageOrigin>,
		) -> DispatchResult {
			T::ResetOrigin::ensure_origin(origin)?;

			let ParkedInfo { count, first_index, next_index, .. } =
				ParkedInfoOf::<T>::get(&*message_origin);
			ensure!(count > 0, Error::<T>::NotParked);
			Released::<T>::try_mutate(|released| {
				match released.iter_mut().find(|(origin, ..)| *origin == *message_origin) {
					// It ends where this one starts.
					Some((_, _, end)) => *end = next_index,
					None => released
						.try_push((*message_origin.clone(), first_index, next_index))
						.map_err(|_| Error::<T>::TooManyReleased)?,
				}
				Ok::<_, Error<T>>(())
			})?;
			ParkedInfoOf::<T>::insert(
				&*message_origin,
				ParkedInfo { first_index: next_index, next_index, ..Default::default() },
			);

			Self::deposit_event(Event::MessagesReleased { message_origin: *message_origin, count });
			Ok(())
		}

		/// Remove a parked message for good.
		///
		/// Whatever it was meant to move on this chain stays where it is. The sending chain has
		/// probably burned its side, so this is for messages that should never have been sent.
		#[pallet::call_index(3)]
		#[pallet::weight(T::DbWeight::get().reads_writes(2, 2))]
		pub fn discard(
			origin: OriginFor<T>,
			message_origin: Box<T::MessageOrigin>,
			index: u32,
		) -> DispatchResult {
			T::AdminOrigin::ensure_origin(origin)?;

			let message =
				Parked::<T>::take(&*message_origin, index).ok_or(Error::<T>::NotParked)?;
			ParkedInfoOf::<T>::mutate(&*message_origin, |info| {
				// A released one no longer counts.
				if index >= info.first_index {
					info.count.saturating_dec();
					info.bytes.saturating_reduce(Self::counted_bytes(&message));
				}
			});

			Self::deposit_event(Event::MessageDiscarded { message_origin: *message_origin, index });
			Ok(())
		}
	}

	#[pallet::view_functions]
	impl<T: Config> Pallet<T> {
		/// How much of each window of `lane` is in use now, in the order of [`LaneState::windows`].
		/// `None` if the lane has no limit.
		pub fn used(lane: T::RuntimeFlowLane) -> Option<Vec<T::Balance>> {
			let now = T::BlockNumberProvider::current_block_number();
			Lanes::<T>::get(lane)
				.map(|state| state.windows.iter().map(|window| window.used(now)).collect())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Note that `amount` flows through `lane`. An amount that would trip the lane is refused
		/// unless it `may_trip`. On an error, nothing is written to storage.
		pub(crate) fn do_note(
			lane: &T::RuntimeFlowLane,
			amount: T::Balance,
			may_trip: bool,
		) -> DispatchResult {
			// Moves nothing, so there is no reason to refuse it, even if the lane is closed.
			if amount.is_zero() {
				return Ok(());
			}
			let Some(mut lane_state) = Lanes::<T>::get(lane) else { return Ok(()) };

			let tripped = lane_state
				.try_note(T::BlockNumberProvider::current_block_number(), amount)
				.and_then(|tripped| match tripped && !may_trip {
					true => Err(Refused::LimitReached),
					false => Ok(tripped),
				})
				.map_err(|refused| {
					// The caller fails and rolls back, so this log is the only trace here.
					log::warn!(target: LOG_TARGET, "{amount:?} refused on lane {lane:?}: {refused:?}");
					match refused {
						Refused::LimitReached => Error::<T>::LimitReached,
						Refused::Tripped => Error::<T>::Tripped,
					}
				})?;

			Lanes::<T>::insert(lane, lane_state);
			if tripped {
				Self::deposit_event(Event::Tripped { lane: lane.clone() });
			}
			Ok(())
		}

		/// Trip those of the lanes in `refusals` that are breakers, unless value of someone else
		/// was noted too. Returns all of them, decoded.
		pub(crate) fn trip(refusals: refusals::Refusals) -> Vec<T::RuntimeFlowLane> {
			let lanes = refusals
				.lanes
				.iter()
				.filter_map(|lane| T::RuntimeFlowLane::decode(&mut &lane[..]).defensive().ok())
				.collect::<Vec<_>>();
			if refusals.others_involved && !lanes.is_empty() {
				log::warn!(target: LOG_TARGET, "not tripping {lanes:?}, others were involved");
				return lanes;
			}
			for lane in &lanes {
				let Some(mut lane_state) = Lanes::<T>::get(lane) else { continue };
				if lane_state.trip() {
					Lanes::<T>::insert(lane, lane_state);
					Self::deposit_event(Event::Tripped { lane: lane.clone() });
				}
			}
			lanes
		}

		/// What a message counts towards [`Config::MaxParkedBytes`].
		fn counted_bytes(message: &[u8]) -> u32 {
			(message.len() as u32).max(MIN_COUNTED_BYTES)
		}

		/// Whether `message` can be parked.
		pub(crate) fn can_park(message: &[u8], message_origin: &T::MessageOrigin) -> bool {
			let parked = ParkedInfoOf::<T>::get(message_origin).bytes;
			let has_room =
				parked.saturating_add(Self::counted_bytes(message)) <= T::MaxParkedBytes::get();
			// The queue it comes from is the one it goes back to. So it is only too long if a
			// runtime upgrade lowered how long a message can be, and it can then never be
			// parked.
			has_room && message.len() as u32 <= MaxMessageLenOf::<T>::get()
		}

		/// Keep a message that [`Self::can_park`].
		pub(crate) fn park(
			message: &[u8],
			message_origin: T::MessageOrigin,
			id: [u8; 32],
			lanes: Vec<T::RuntimeFlowLane>,
		) {
			let index = ParkedInfoOf::<T>::mutate(&message_origin, |info| {
				let index = info.next_index;
				info.count.saturating_inc();
				info.bytes.saturating_accrue(Self::counted_bytes(message));
				info.next_index.saturating_inc();
				index
			});
			let message = BoundedVec::truncate_from(message.to_vec());
			Parked::<T>::insert(&message_origin, index, message);
			Self::deposit_event(Event::MessageParked { message_origin, index, id, lanes });
		}

		/// Put released messages back in the queue, as far as there is weight for it.
		fn enqueue_released(meter: &mut WeightMeter) {
			if meter.try_consume(T::DbWeight::get().reads_writes(1, 1)).is_err() {
				return;
			}
			let released = Released::<T>::get();
			if released.is_empty() {
				return;
			}

			let mut left = Vec::new();
			for (message_origin, next, end) in released {
				let next = Self::enqueue_range(&message_origin, next, end, meter);
				if next < end {
					left.push((message_origin, next, end));
				}
			}
			// Start with another origin next time, so that one with many messages does not hold up
			// the others.
			if !left.is_empty() {
				left.rotate_left(1);
			}
			Released::<T>::put(BoundedVec::truncate_from(left));
		}

		/// Put the released messages of an origin from `next` to before `end` back in the queue, as
		/// far as possible. Returns the first that has to wait, or `end`.
		///
		/// They wait while the queue of their origin has more than a page to process. What fills
		/// the queue may drop new messages if it is too long, as the queue for messages of
		/// sibling parachains does. So releasing many messages must never make it long.
		fn enqueue_range(
			message_origin: &T::MessageOrigin,
			mut next: u32,
			end: u32,
			meter: &mut WeightMeter,
		) -> u32 {
			let is_short = || T::MessageQueue::footprint(message_origin.clone()).ready_pages <= 1;
			let bytes = |bytes: u32| Weight::from_parts(0, bytes.into());
			let longest = bytes(MaxMessageLenOf::<T>::get());
			let base = T::DbWeight::get().reads_writes(4, 3);
			// The last page of the queue, which they are added to. It is only read once per block,
			// and is as long as the longest message at most.
			let mut page = longest;

			while next < end {
				if meter.try_consume(T::DbWeight::get().reads(2)).is_err() {
					break;
				}
				// Not there if it was discarded. Those are skipped even if the queue is long.
				if Parked::<T>::contains_key(message_origin, next) &&
					(!is_short() || !meter.can_consume(base + page + longest))
				{
					break;
				}
				if let Some(message) = Parked::<T>::take(message_origin, next) {
					meter.consume(base + page + bytes(message.len() as u32));
					page = Weight::zero();
					T::MessageQueue::enqueue_message(
						message.as_bounded_slice(),
						message_origin.clone(),
					);
				}
				next.saturating_inc();
			}
			next
		}
	}
}

impl<T: Config, Lane: Into<T::RuntimeFlowLane>, Amount: Into<T::Balance>> FlowLimit<Lane, Amount>
	for Pallet<T>
{
	fn note(lane: Lane, amount: Amount) -> DispatchResult {
		let lane = lane.into();
		Self::do_note(&lane, amount.into(), true).inspect_err(|_| refusals::insert(lane.encode()))
	}

	fn note_on_behalf(lane: Lane, amount: Amount) -> DispatchResult {
		Self::do_note(&lane.into(), amount.into(), false)
			.inspect(|()| refusals::set_others_involved())
	}
}
