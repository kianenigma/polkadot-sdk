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

//! The limits of a lane and their math.

use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
	traits::Get, BoundedVec, CloneNoBound, DebugNoBound, EqNoBound, PartialEqNoBound,
};
use scale_info::TypeInfo;
use sp_runtime::{
	helpers_128bit::multiply_by_rational_with_rounding,
	traits::{AtLeast32BitUnsigned, Zero},
	Perbill, Rounding, SaturatedConversion,
};

/// One window of a lane's limit, a leaky bucket: what goes through fills it, and it empties at a
/// steady `cap / window` per block.
///
/// What it guarantees:
///
/// - **Bursts:** at most `cap` can go through at once, in one block or in a run of blocks, from an
///   empty window.
/// - **Any period:** over any `t` blocks, at most `cap * (1 + t / window)` goes through. So at most
///   twice `cap` in any `window` blocks: a full burst, then `cap` more as it empties.
/// - **Rate:** over a long period, at most `cap` per `window` blocks on average.
///
/// What it does not guarantee: at most `cap` in every span of `window` blocks, as a sliding
/// window would. Pick `cap` for the largest burst you accept, and `cap / window` for the rate.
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
	/// The most that can be in use at once, so the largest burst.
	pub cap: Balance,
	/// The number of blocks in which a full window empties.
	pub window: BlockNumber,
}

/// What a lane does when it fills up.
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
pub enum Mode {
	/// Refuse what does not fit, and recover on its own as used capacity comes back.
	///
	/// Guarantees what each window guarantees, see [`Limit`]: it slows a flow down to the rate of
	/// its tightest window, and never stops it. Messages from other chains that it refused still
	/// have to be released, see [`crate::ParkRefused`].
	#[codec(index = 0)]
	Leaky,
	/// Like [`Mode::Leaky`], and also trip once a note fills any window to `trip_at` of its cap
	/// or more, or is refused because it does not fit. A tripped lane refuses everything until it
	/// is reset.
	///
	/// Guarantees what [`Mode::Leaky`] guarantees, and also: a flow that pushes any window past
	/// `trip_at`, or tries to, stops completely, until someone with the reset origin looks at it.
	/// A flow that stays below `trip_at` in every window is never stopped. So a breaker suits a
	/// lane where heavy use means something is wrong, and a leaky lane suits one where heavy use
	/// is legitimate but should be spread out.
	///
	/// A flow that others move on behalf of its owners, see
	/// [`frame_support::traits::FlowLimit::note_on_behalf`], never trips the lane. It is refused
	/// where it would, so it stays at the rate of the windows instead. Someone who can have others
	/// move their value can avoid a trip this way, so do not rely on [`crate::Event::Tripped`]
	/// alone to notice.
	///
	/// Tripping on a refused note needs help from outside of the call that made it, see
	/// [`crate::TripOnRefusal`], which also has exceptions. Without that, the lane only trips on
	/// what it let through.
	#[codec(index = 1)]
	Breaker {
		/// The share of a window's cap whose use trips the lane.
		trip_at: Perbill,
	},
}

impl Mode {
	/// Whether this is [`Mode::Breaker`].
	pub fn is_breaker(&self) -> bool {
		matches!(self, Self::Breaker { .. })
	}
}

/// The limit of a lane: one or more windows, all checked by a single note, and what to do when
/// one fills up.
///
/// For example, at most 10k a day, 50k a week and 150k a month is three windows of one lane.
///
/// See [`Self::validate`] for which limits make sense.
///
/// This is only what is passed to [`crate::Pallet::set_limit`] and shown in its event. What is
/// stored, and what the math works on, is [`LaneState`].
#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	MaxEncodedLen,
	TypeInfo,
	CloneNoBound,
	PartialEqNoBound,
	EqNoBound,
	DebugNoBound,
)]
#[scale_info(skip_type_params(MaxWindows))]
#[codec(mel_bound(Balance: MaxEncodedLen, BlockNumber: MaxEncodedLen))]
pub struct LaneLimit<Balance, BlockNumber, MaxWindows: Get<u32>>
where
	Balance: Clone + PartialEq + Eq + core::fmt::Debug,
	BlockNumber: Clone + PartialEq + Eq + core::fmt::Debug,
{
	/// The windows. A note must fit in every one of them.
	pub windows: BoundedVec<Limit<Balance, BlockNumber>, MaxWindows>,
	/// What the lane does when it fills up.
	pub mode: Mode,
}

/// Why a [`LaneLimit`] makes no sense, see [`LaneLimit::validate`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidLimit {
	/// There are no windows.
	NoWindows,
	/// A window is zero blocks long.
	ZeroWindow,
	/// A window can never refuse anything that another window lets through.
	RedundantWindow,
}

impl<Balance, BlockNumber, MaxWindows> LaneLimit<Balance, BlockNumber, MaxWindows>
where
	Balance: AtLeast32BitUnsigned + Copy + core::fmt::Debug,
	BlockNumber: AtLeast32BitUnsigned + Copy + core::fmt::Debug,
	MaxWindows: Get<u32>,
{
	/// Check that every window can matter.
	///
	/// A window `a` can never refuse anything if another window `b` is at least as tight on both
	/// counts: `b.cap <= a.cap` and `b.cap / b.window <= a.cap / a.window`. What `b` lets through
	/// is then at most `b.cap` at once and comes at most at `b`'s rate, which `a` drains at least
	/// as fast, so `a` never holds more than `b.cap`. For example, 100k a week next to 10k a day:
	/// a day lets at most 10k through at once and 70k a week on average, so the week never holds
	/// more than 10k of its 100k. The same holds for 250k a month next to 50k a week.
	pub fn validate(&self) -> Result<(), InvalidLimit> {
		if self.windows.is_empty() {
			return Err(InvalidLimit::NoWindows);
		}
		if self.windows.iter().any(|limit| limit.window.is_zero()) {
			return Err(InvalidLimit::ZeroWindow);
		}

		let redundant = |a: &Limit<Balance, BlockNumber>, b: &Limit<Balance, BlockNumber>| {
			// `b.cap / b.window <= a.cap / a.window`, as `ceil(b.cap * a.window / b.window) <=
			// a.cap`. A result that does not fit in 128 bits is more than any cap.
			let b_rate_within_a = multiply_by_rational_with_rounding(
				b.cap.saturated_into(),
				a.window.saturated_into(),
				b.window.saturated_into(),
				Rounding::Up,
			)
			.is_some_and(|scaled| scaled <= a.cap.saturated_into());
			b.cap <= a.cap && b_rate_within_a
		};
		for (i, a) in self.windows.iter().enumerate() {
			for (j, b) in self.windows.iter().enumerate() {
				if i != j && redundant(a, b) {
					return Err(InvalidLimit::RedundantWindow);
				}
			}
		}
		Ok(())
	}
}

/// One window of a lane and how much of it is used.
///
/// What is in use at block `now` is [`Self::noted`] minus what came back since [`Self::since`],
/// which is `cap * (now - since) / window` rounded down. [`Self::since`] only moves when the window
/// is found empty, so this rounding happens once on the whole period and does not add up, however
/// often the lane is used. Over a period of `t` blocks a window therefore passes at most
/// `cap * (1 + t / window)`.
#[derive(Encode, Decode, MaxEncodedLen, TypeInfo, Clone, Copy, PartialEq, Eq, Debug)]
pub struct WindowState<Balance, BlockNumber> {
	/// The limit of the window.
	pub limit: Limit<Balance, BlockNumber>,
	/// Everything that was noted since [`Self::since`].
	pub noted: Balance,
	/// The block in which the window was last found empty.
	pub since: BlockNumber,
}

impl<Balance: AtLeast32BitUnsigned + Copy, BlockNumber: AtLeast32BitUnsigned + Copy>
	WindowState<Balance, BlockNumber>
{
	/// A window with `limit` that is empty at `now`.
	pub fn new(limit: Limit<Balance, BlockNumber>, now: BlockNumber) -> Self {
		Self { limit, noted: Zero::zero(), since: now }
	}

	/// How much of [`Limit::cap`] is in use at `now`.
	pub fn used(&self, now: BlockNumber) -> Balance {
		let elapsed = now.saturating_sub(self.since);
		// What came back since `since`: `cap * elapsed / window`, rounded down so that it never
		// gives back more than it should.
		//
		// `None` means the exact value does not fit in 128 bits. It is then more than any
		// `Balance` can hold, so more than `noted`: everything noted has come back, and the window
		// is empty. `Balance::max_value()` says exactly that, since `noted - back` saturates to
		// zero, and does not let more through than an exact answer would. The same holds when the
		// value fits in 128 bits but not in `Balance`, and `saturated_into` caps it. A zero
		// `window` would also give `None`, but `LaneLimit::validate` rejects it.
		let back = multiply_by_rational_with_rounding(
			self.limit.cap.saturated_into(),
			elapsed.saturated_into(),
			self.limit.window.saturated_into(),
			Rounding::Down,
		)
		.map_or_else(Balance::max_value, |back| back.saturated_into());
		self.noted.saturating_sub(back)
	}

	/// Whether `amount` fits in what is left of [`Limit::cap`] at `now`.
	pub fn fits(&self, now: BlockNumber, amount: Balance) -> bool {
		self.used(now).checked_add(&amount).is_some_and(|used| used <= self.limit.cap)
	}

	/// Note `amount` at `now`. Fails, without changing anything, if it does not [`Self::fits`].
	pub fn try_note(&mut self, now: BlockNumber, amount: Balance) -> Result<(), ()> {
		if !self.fits(now, amount) {
			return Err(());
		}

		let used = self.used(now);
		match self.noted.checked_add(&amount) {
			Some(noted) if !used.is_zero() => self.noted = noted,
			// The window is empty, so nothing is lost by counting from `now`. This is also the
			// way out if `noted` overflows, at the cost of one more rounding.
			_ => {
				self.noted = used.saturating_add(amount);
				self.since = now;
			},
		}
		Ok(())
	}
}

/// Why a note was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
	/// The amount does not fit in a window.
	LimitReached,
	/// The lane is tripped.
	Tripped,
}

/// The limit of a lane and how much of it is used.
#[derive(
	Encode, Decode, MaxEncodedLen, TypeInfo, CloneNoBound, PartialEqNoBound, EqNoBound, DebugNoBound,
)]
#[scale_info(skip_type_params(MaxWindows))]
#[codec(mel_bound(Balance: MaxEncodedLen, BlockNumber: MaxEncodedLen))]
pub struct LaneState<Balance, BlockNumber, MaxWindows: Get<u32>>
where
	Balance: Clone + PartialEq + Eq + core::fmt::Debug,
	BlockNumber: Clone + PartialEq + Eq + core::fmt::Debug,
{
	/// The windows of the limit, in the same order, and how much of each is used.
	pub windows: BoundedVec<WindowState<Balance, BlockNumber>, MaxWindows>,
	/// What the lane does when it fills up.
	pub mode: Mode,
	/// Whether the lane is tripped, see [`Mode::Breaker`].
	pub tripped: bool,
}

impl<Balance, BlockNumber, MaxWindows> LaneState<Balance, BlockNumber, MaxWindows>
where
	Balance: AtLeast32BitUnsigned + Copy + core::fmt::Debug,
	BlockNumber: AtLeast32BitUnsigned + Copy + core::fmt::Debug,
	MaxWindows: Get<u32>,
{
	/// A lane with `limit`, empty at `now`.
	pub fn new(limit: LaneLimit<Balance, BlockNumber, MaxWindows>, now: BlockNumber) -> Self {
		let windows = limit
			.windows
			.iter()
			.map(|limit| WindowState::new(*limit, now))
			.collect::<Vec<_>>();
		Self { windows: BoundedVec::truncate_from(windows), mode: limit.mode, tripped: false }
	}

	/// Note `amount` at `now`, in every window. Returns whether this tripped the lane.
	///
	/// Fails, without changing anything, if the lane is tripped or `amount` does not fit in a
	/// window.
	pub fn try_note(&mut self, now: BlockNumber, amount: Balance) -> Result<bool, Refused> {
		if self.tripped {
			return Err(Refused::Tripped);
		}
		if !self.windows.iter().all(|window| window.fits(now, amount)) {
			return Err(Refused::LimitReached);
		}

		for window in self.windows.iter_mut() {
			window.try_note(now, amount).map_err(|()| Refused::LimitReached)?;
		}

		if let Mode::Breaker { trip_at } = self.mode {
			self.tripped = self
				.windows
				.iter()
				.any(|window| window.used(now) >= trip_at.mul_ceil(window.limit.cap));
		}
		Ok(self.tripped)
	}

	/// Trip the lane because it refused a note, if it is a [`Mode::Breaker`]. Returns whether this
	/// tripped the lane.
	pub fn trip(&mut self) -> bool {
		let trips = self.mode.is_breaker() && !self.tripped;
		self.tripped |= trips;
		trips
	}

	/// Replace the limit at `now`.
	///
	/// A window of the same length as an old one keeps what is in use of it; any other window
	/// starts empty. A tripped lane stays tripped, unless it becomes a [`Mode::Leaky`] one, which
	/// is never tripped.
	pub fn set_limit(
		&mut self,
		now: BlockNumber,
		limit: LaneLimit<Balance, BlockNumber, MaxWindows>,
	) {
		let windows = limit
			.windows
			.iter()
			.map(|limit| {
				let used = self
					.windows
					.iter()
					.find(|old| old.limit.window == limit.window)
					.map_or_else(Zero::zero, |old| old.used(now));
				WindowState { limit: *limit, noted: used, since: now }
			})
			.collect::<Vec<_>>();
		self.windows = BoundedVec::truncate_from(windows);
		self.mode = limit.mode;
		self.tripped &= self.mode.is_breaker();
	}

	/// Untrip the lane and empty every window.
	pub fn reset(&mut self, now: BlockNumber) {
		for window in self.windows.iter_mut() {
			*window = WindowState::new(window.limit, now);
		}
		self.tripped = false;
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use frame_support::traits::ConstU32;

	fn window_state(cap: u128, window: u32) -> WindowState<u128, u32> {
		WindowState::new(Limit { cap, window }, 0)
	}

	#[test]
	fn fills_up_to_cap_and_no_further() {
		// Given
		let mut state = window_state(100, 10);

		// When
		assert_eq!(state.try_note(0, 60), Ok(()));
		assert_eq!(state.try_note(0, 40), Ok(()));

		// Then
		assert_eq!(state.used(0), 100);
		let full = state;
		assert_eq!(state.try_note(0, 1), Err(()));
		assert_eq!(state, full, "a failed note changes nothing");
		assert_eq!(state.try_note(0, 0), Ok(()));
	}

	#[test]
	fn capacity_comes_back_linearly() {
		// Given
		let mut state = window_state(100, 10);
		assert_eq!(state.try_note(0, 100), Ok(()));

		// Then
		assert_eq!(state.used(1), 90);
		assert_eq!(state.used(5), 50);
		assert_eq!(state.used(10), 0);
		assert_eq!(state.used(1_000), 0);

		// When
		assert_eq!(state.try_note(5, 51), Err(()));
		assert_eq!(state.try_note(5, 50), Ok(()));

		// Then
		assert_eq!(state.used(5), 100);
		assert_eq!(state.used(10), 50);
		assert_eq!(state.used(15), 0);
	}

	#[test]
	fn comes_back_rounded_down() {
		// Given
		let mut state = window_state(10, 3);
		assert_eq!(state.try_note(0, 10), Ok(()));

		// Then: 3.33 and 6.67 came back.
		assert_eq!(state.used(1), 7);
		assert_eq!(state.used(2), 4);
		assert_eq!(state.used(3), 0);
	}

	#[test]
	fn rounding_does_not_add_up_when_used_every_block() {
		// Given: less than one unit comes back per block.
		let mut state = window_state(10, 1_000);
		assert_eq!(state.try_note(0, 10), Ok(()));

		// When: the lane is touched in every block.
		for now in 1..=500 {
			assert_eq!(state.try_note(now, 0), Ok(()));
		}

		// Then: exactly half is back, and the rest follows.
		assert_eq!(state.used(500), 5);
		assert_eq!(state.used(1_000), 0);
	}

	#[test]
	fn matches_the_exact_formula_while_in_use() {
		// Given
		let (cap, window) = (1_000_003u128, 977u32);
		let mut state = window_state(cap, window);
		let mut noted = 0u128;

		// When: more than comes back is noted in every block, so the lane never empties.
		for now in 0..500u32 {
			let amount = cap / window as u128 + 1;
			if state.try_note(now, amount).is_ok() {
				noted += amount;
			}

			// Then
			assert_eq!(state.used(now), noted - cap * now as u128 / window as u128);
			assert!(state.used(now) <= cap);
		}
	}

	#[test]
	fn never_passes_more_than_the_bound() {
		for (cap, window) in [(1u128, 1u32), (7, 3), (10, 1_000), (1_000_000_007, 14_400), (5, 5)] {
			// A deterministic sequence of pseudo random numbers.
			let mut seed = 0x2545_f491_4f6c_dd1du64;
			let mut random = |below: u128| {
				seed ^= seed << 13;
				seed ^= seed >> 7;
				seed ^= seed << 17;
				seed as u128 % below
			};

			let mut state = window_state(cap, window);
			let mut passed = Vec::new();
			let mut now = 0u32;
			for _ in 0..5_000 {
				now += random(3) as u32;
				let amount = random(cap + 2);
				if state.try_note(now, amount).is_ok() {
					passed.push((now, amount));
				}
				assert!(state.used(now) <= cap);
			}

			// Whatever the period, what passed in it is at most `cap * (1 + t / window)`.
			for (i, (from, _)) in passed.iter().enumerate().step_by(97) {
				let mut total = 0u128;
				for (at, amount) in &passed[i..] {
					total += amount;
					let t = (at - from) as u128;
					assert!(
						total * window as u128 <= cap * (window as u128 + t),
						"cap {cap}, window {window}: {total} passed in {t} blocks",
					);
				}
			}
		}
	}

	#[test]
	fn big_numbers_do_not_overflow() {
		// Given
		let mut state = window_state(u128::MAX, 1);

		// When
		assert_eq!(state.try_note(0, u128::MAX), Ok(()));

		// Then
		assert_eq!(state.try_note(0, 1), Err(()));
		assert_eq!(state.used(u32::MAX), 0);
		assert_eq!(state.try_note(u32::MAX, u128::MAX), Ok(()));

		// Given: `noted` cannot hold the second note, so the lane starts counting from block 1.
		let mut state = window_state(u128::MAX, 2);
		assert_eq!(state.try_note(0, u128::MAX), Ok(()));

		// When
		assert_eq!(state.try_note(1, u128::MAX / 2), Ok(()));

		// Then
		assert_eq!(state.used(1), u128::MAX);
		assert_eq!(state.used(3), 0);
	}

	fn lane(windows: &[(u128, u32)], mode: Mode) -> LaneState<u128, u32, ConstU32<3>> {
		LaneState::new(limit(windows, mode), 0)
	}

	fn limit(windows: &[(u128, u32)], mode: Mode) -> LaneLimit<u128, u32, ConstU32<3>> {
		let windows =
			windows.iter().map(|&(cap, window)| Limit { cap, window }).collect::<Vec<_>>();
		LaneLimit { windows: BoundedVec::truncate_from(windows), mode }
	}

	#[test]
	fn validate_rejects_windows_that_never_refuse() {
		let check = |windows: &[(u128, u32)]| limit(windows, Mode::Leaky).validate();

		assert_eq!(check(&[]), Err(InvalidLimit::NoWindows));
		assert_eq!(check(&[(10, 0)]), Err(InvalidLimit::ZeroWindow));
		assert_eq!(check(&[(10, 10)]), Ok(()));

		// A day of 10 blocks, a week of 70, a month of 300.
		assert_eq!(check(&[(10, 10), (35, 70)]), Ok(()));
		assert_eq!(check(&[(10, 10), (50, 70), (150, 300)]), Ok(()));
		// The week drains faster than the day fills it.
		assert_eq!(check(&[(10, 10), (100, 70)]), Err(InvalidLimit::RedundantWindow));
		// The month drains faster than the week fills it.
		assert_eq!(check(&[(10, 10), (50, 70), (250, 300)]), Err(InvalidLimit::RedundantWindow));
		// The day refills slower than the week, and has a smaller cap: the week never refuses.
		assert_eq!(check(&[(10, 100), (50, 70)]), Err(InvalidLimit::RedundantWindow));
		// The same rate, so the larger cap never refuses.
		assert_eq!(check(&[(10, 10), (70, 70)]), Err(InvalidLimit::RedundantWindow));
		// The same window twice.
		assert_eq!(check(&[(10, 10), (10, 10)]), Err(InvalidLimit::RedundantWindow));
		// Big numbers do not overflow: a big slow window and a smaller fast one both matter.
		assert_eq!(check(&[(u128::MAX, u32::MAX), (u128::MAX / 2, 1)]), Ok(()));
		assert_eq!(
			check(&[(u128::MAX, 1), (u128::MAX / 2, u32::MAX)]),
			Err(InvalidLimit::RedundantWindow)
		);
	}

	#[test]
	fn a_new_limit_keeps_what_is_in_use() {
		// Given
		let mut lane = lane(&[(100, 10)], Mode::Leaky);
		assert_eq!(lane.try_note(0, 100), Ok(false));

		// When: half is back, and the cap is lowered below what is in use.
		lane.set_limit(5, limit(&[(20, 10)], Mode::Leaky));

		// Then: nothing passes until what is in use is below the new cap.
		assert_eq!(lane.windows[0].used(5), 50);
		assert_eq!(lane.try_note(5, 1), Err(Refused::LimitReached));
		assert_eq!(lane.windows[0].used(20), 20);
		assert_eq!(lane.try_note(20, 1), Err(Refused::LimitReached));
		assert_eq!(lane.try_note(21, 1), Ok(false));
	}

	#[test]
	fn a_note_must_fit_in_every_window() {
		// Given: 10 per 10 blocks and 15 per 100 blocks.
		let mut lane = lane(&[(10, 10), (15, 100)], Mode::Leaky);

		// When
		assert_eq!(lane.try_note(0, 10), Ok(false));

		// Then: after 10 blocks the short window is empty, while the long one gave back 1 of 10.
		assert_eq!(lane.try_note(10, 7), Err(Refused::LimitReached));
		assert_eq!(lane.try_note(10, 6), Ok(false));
		assert_eq!(lane.windows[0].used(10), 6);
		assert_eq!(lane.windows[1].used(10), 15);
	}

	#[test]
	fn a_breaker_trips_on_what_it_lets_through_and_stays_tripped() {
		// Given: trips at half of the cap.
		let mut lane = lane(&[(100, 10)], Mode::Breaker { trip_at: Perbill::from_percent(50) });

		// When: a note that does not fit is refused, and does not trip it.
		assert_eq!(lane.try_note(0, 101), Err(Refused::LimitReached));
		assert!(!lane.tripped);

		// Then: one that fills half of the cap trips it, and it stays tripped after recovering.
		assert_eq!(lane.try_note(0, 49), Ok(false));
		assert_eq!(lane.try_note(0, 1), Ok(true));
		assert_eq!(lane.try_note(1_000, 1), Err(Refused::Tripped));

		// When
		lane.reset(1_000);

		// Then
		assert!(!lane.tripped);
		assert_eq!(lane.try_note(1_000, 49), Ok(false));
	}

	#[test]
	fn a_block_number_that_goes_back_gives_nothing_back() {
		// Given
		let mut state = window_state(100, 10);
		assert_eq!(state.try_note(50, 100), Ok(()));

		// Then
		assert_eq!(state.used(40), 100);
	}
}
