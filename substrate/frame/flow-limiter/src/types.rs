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

/// One window of a lane's limit: at most `cap` can flow at once, and used capacity comes back
/// linearly, all of it within `window` blocks.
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
	/// The number of blocks in which a fully used window becomes fully available again.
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
	#[codec(index = 0)]
	Leaky,
	/// Like [`Mode::Leaky`], and also trip once a note fills any window to `trip_at` of its cap
	/// or more. A tripped lane refuses everything until it is reset.
	///
	/// A note that is refused cannot trip the lane: it fails, and the failed call's changes are
	/// rolled back, the trip included. Nothing flowed, so nothing is lost, but the lane only trips
	/// on what it let through. Set `trip_at` below 100% for it to trip before the cap refuses.
	#[codec(index = 1)]
	Breaker {
		/// The share of a window's cap whose use trips the lane.
		trip_at: Perbill,
	},
}

/// The limit of a lane: one or more windows, all checked by a single note, and what to do when
/// one fills up.
///
/// For example, at most 10k a day, 50k a week and 250k a month is three windows of one lane.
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

/// One window of a lane and how much of it is used.
///
/// What is in use at block `now` is [`Self::noted`] minus what came back since [`Self::since`],
/// which is `cap * (now - since) / window` rounded down. [`Self::since`] only moves when the window
/// is found empty, so this rounding happens once on the whole period and does not add up, however
/// often the lane is used. Over a period of `t` blocks a window therefore passes at most
/// `cap * (1 + t / window)`.
#[derive(Encode, Decode, MaxEncodedLen, TypeInfo, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bucket<Balance, BlockNumber> {
	/// The limit of the window.
	pub limit: Limit<Balance, BlockNumber>,
	/// Everything that was noted since [`Self::since`].
	pub noted: Balance,
	/// The block in which the window was last found empty.
	pub since: BlockNumber,
}

impl<Balance: AtLeast32BitUnsigned + Copy, BlockNumber: AtLeast32BitUnsigned + Copy>
	Bucket<Balance, BlockNumber>
{
	/// A window with `limit` that is empty at `now`.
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
	/// One bucket per window of the limit, in the same order.
	pub buckets: BoundedVec<Bucket<Balance, BlockNumber>, MaxWindows>,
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
		let buckets =
			limit.windows.iter().map(|limit| Bucket::new(*limit, now)).collect::<Vec<_>>();
		Self { buckets: BoundedVec::truncate_from(buckets), mode: limit.mode, tripped: false }
	}

	/// Note `amount` at `now`, in every window. Returns whether this tripped the lane.
	///
	/// Fails, without changing anything, if the lane is tripped or `amount` does not fit in a
	/// window.
	pub fn try_note(&mut self, now: BlockNumber, amount: Balance) -> Result<bool, Refused> {
		if self.tripped {
			return Err(Refused::Tripped);
		}
		if !self.buckets.iter().all(|bucket| bucket.fits(now, amount)) {
			return Err(Refused::LimitReached);
		}

		for bucket in self.buckets.iter_mut() {
			bucket.try_note(now, amount).map_err(|()| Refused::LimitReached)?;
		}

		if let Mode::Breaker { trip_at } = self.mode {
			self.tripped = self
				.buckets
				.iter()
				.any(|bucket| bucket.used(now) >= trip_at.mul_ceil(bucket.limit.cap));
		}
		Ok(self.tripped)
	}

	/// Replace the limit at `now`.
	///
	/// A window of the same length as an old one keeps what is in use of it; any other window
	/// starts empty. Whether the lane is tripped is kept.
	pub fn set_limit(
		&mut self,
		now: BlockNumber,
		limit: LaneLimit<Balance, BlockNumber, MaxWindows>,
	) {
		let buckets = limit
			.windows
			.iter()
			.map(|limit| {
				let used = self
					.buckets
					.iter()
					.find(|old| old.limit.window == limit.window)
					.map_or_else(Zero::zero, |old| old.used(now));
				Bucket { limit: *limit, noted: used, since: now }
			})
			.collect::<Vec<_>>();
		self.buckets = BoundedVec::truncate_from(buckets);
		self.mode = limit.mode;
	}

	/// Untrip the lane and empty every window.
	pub fn reset(&mut self, now: BlockNumber) {
		for bucket in self.buckets.iter_mut() {
			*bucket = Bucket::new(bucket.limit, now);
		}
		self.tripped = false;
	}
}
