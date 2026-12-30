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

//! Tests of the pallet, through a pallet that limits its transfers with it.

use crate::{mock::*, Error, Event, LaneLimit, LaneState, Lanes, Limit, Mode, WindowState};
use frame_support::{assert_noop, assert_ok, traits::ConstU32, BoundedVec};
use pallet_transfers::{FlowLane, Transferred};
use sp_runtime::{DispatchError, Perbill};

const DOT: AssetId = 0;
const USD: AssetId = 1;

fn lane(asset: AssetId) -> Box<RuntimeFlowLane> {
	Box::new(FlowLane::Transfer(asset).into())
}

fn limit(windows: &[(Balance, u64)], mode: Mode) -> LaneLimit<Balance, u64, ConstU32<3>> {
	let windows = windows.iter().map(|&(cap, window)| Limit { cap, window }).collect::<Vec<_>>();
	LaneLimit { windows: BoundedVec::truncate_from(windows), mode }
}

fn transfer(asset: AssetId, amount: Balance) -> sp_runtime::DispatchResult {
	Transfers::transfer(RuntimeOrigin::signed(1), asset, amount)
}

/// What the pallet stores for a lane.
fn stored(asset: AssetId) -> LaneState<Balance, u64, ConstU32<3>> {
	Lanes::<Test>::get(*lane(asset)).expect("the lane has a limit")
}

/// A window with `cap` per `window` blocks, `noted` since block `since`.
fn window_state(
	cap: Balance,
	window: u64,
	noted: Balance,
	since: u64,
) -> WindowState<Balance, u64> {
	WindowState { limit: Limit { cap, window }, noted, since }
}

fn lane_state(
	windows: Vec<WindowState<Balance, u64>>,
	mode: Mode,
	tripped: bool,
) -> LaneState<Balance, u64, ConstU32<3>> {
	LaneState { windows: BoundedVec::truncate_from(windows), mode, tripped }
}

/// Documents what the pallet stores, for a leaky and a breaker lane. The other tests check
/// behaviour; this one shows the state behind it.
///
/// A window stores everything `noted` since block `since`, the block it was last found empty.
/// What is in use at block `now` is `noted - cap * (now - since) / window`.
#[test]
fn flow_limiter_state() {
	new_test_ext().execute_with(|| {
		let breaker = Mode::Breaker { trip_at: Perbill::from_percent(80) };

		// When: DOT gets a leaky limit of 100 per 10 blocks, USD a breaker limit of 10 per 10
		// blocks and 35 per 70 blocks, in block 1.
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(DOT),
			Some(limit(&[(100, 10)], Mode::Leaky))
		));
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(USD),
			Some(limit(&[(10, 10), (35, 70)], breaker))
		));

		// Then: both start empty.
		assert_eq!(stored(DOT), lane_state(vec![window_state(100, 10, 0, 1)], Mode::Leaky, false));
		assert_eq!(
			stored(USD),
			lane_state(
				vec![window_state(10, 10, 0, 1), window_state(35, 70, 0, 1)],
				breaker,
				false
			)
		);

		// When: 60 DOT in block 1, and 20 more in block 6.
		assert_ok!(transfer(DOT, 60));
		roll_to(6);
		assert_ok!(transfer(DOT, 20));

		// Then: 80 noted since block 1. In use in block 6: 80 - 100 * 5 / 10 = 30.
		assert_eq!(stored(DOT), lane_state(vec![window_state(100, 10, 80, 1)], Mode::Leaky, false));
		assert_eq!(stored(DOT).windows[0].used(6), 30);

		// When: 5 DOT in block 20, when the window has long been empty.
		roll_to(20);
		assert_ok!(transfer(DOT, 5));

		// Then: it counts from block 20 again.
		assert_eq!(stored(DOT), lane_state(vec![window_state(100, 10, 5, 20)], Mode::Leaky, false));

		// When: 8 USD in block 20. The day window reaches 80% of its cap.
		assert_ok!(transfer(USD, 8));

		// Then: 8 noted in both windows, and the lane is tripped.
		assert_eq!(
			stored(USD),
			lane_state(
				vec![window_state(10, 10, 8, 20), window_state(35, 70, 8, 20)],
				breaker,
				true
			)
		);

		// When: it is reset in block 30.
		roll_to(30);
		assert_ok!(FlowLimiter::reset(RuntimeOrigin::signed(RESETTER), lane(USD)));

		// Then: both windows are empty from block 30, and it is no longer tripped.
		assert_eq!(
			stored(USD),
			lane_state(
				vec![window_state(10, 10, 0, 30), window_state(35, 70, 0, 30)],
				breaker,
				false
			)
		);
	});
}

#[test]
fn a_lane_without_a_limit_is_not_limited() {
	new_test_ext().execute_with(|| {
		// When
		assert_ok!(transfer(DOT, 1_000_000));

		// Then: nothing is tracked.
		assert_eq!(Transferred::<Test>::get(DOT), 1_000_000);
		assert_eq!(crate::Lanes::<Test>::iter().count(), 0);
	});
}

#[test]
fn a_leaky_lane_refuses_what_does_not_fit_and_recovers() {
	new_test_ext().execute_with(|| {
		// Given: 100 DOT per 10 blocks.
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(DOT),
			Some(limit(&[(100, 10)], Mode::Leaky))
		));

		// When
		assert_ok!(transfer(DOT, 100));

		// Then: the transfer that does not fit fails and moves nothing.
		assert_noop!(transfer(DOT, 1), Error::<Test>::LimitReached);
		assert_eq!(Transferred::<Test>::get(DOT), 100);

		// Then: other lanes are not affected.
		assert_ok!(transfer(USD, 1_000));

		// When: half the window passed.
		roll_to(6);

		// Then
		assert_noop!(transfer(DOT, 51), Error::<Test>::LimitReached);
		assert_ok!(transfer(DOT, 50));
	});
}

/// The first block of `day`, with a day of 10 blocks and the limit set in block 1.
fn day(day: u64) -> u64 {
	1 + day * 10
}

/// A pallet such as the PSM limits minting to 10 a day and 35 a week, with one lane and one
/// `note`.
///
/// Each window gives back capacity continuously: the day 1 per block, the week 35 per 70 blocks,
/// so 5 a day. Using the daily maximum every day therefore fills the week on day 5. From then on
/// only the 5 a day the week gives back can flow, even though the day has room for 10.
#[test]
fn daily_and_weekly_limits_in_one_lane() {
	new_test_ext().execute_with(|| {
		// Given: 10 per 10 blocks (a day) and 35 per 70 blocks (a week).
		let windows = [(10, 10), (35, 70)];
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(USD),
			Some(limit(&windows, Mode::Leaky))
		));

		// Day 0: the day is used up at once, and refuses more.
		assert_ok!(transfer(USD, 10));
		assert_noop!(transfer(USD, 1), Error::<Test>::LimitReached);

		// Day 1: the day is used gradually.
		roll_to(day(1));
		assert_ok!(transfer(USD, 4));
		roll_to(day(1) + 3);
		assert_ok!(transfer(USD, 3));
		roll_to(day(1) + 6);
		assert_ok!(transfer(USD, 3));

		// Days 2 to 5: the daily maximum each day.
		roll_to(day(2));
		assert_ok!(transfer(USD, 10));
		roll_to(day(3));
		assert_ok!(transfer(USD, 10));
		roll_to(day(4));
		assert_ok!(transfer(USD, 10));
		roll_to(day(5));
		assert_ok!(transfer(USD, 10));

		// Day 5: 60 went through, and the week is full.
		assert_eq!(Transferred::<Test>::get(USD), 60);
		assert_noop!(transfer(USD, 1), Error::<Test>::LimitReached);

		// Days 6 and 7: the day has room for 10, but the week only gave back 5.
		roll_to(day(6));
		assert_noop!(transfer(USD, 10), Error::<Test>::LimitReached);
		assert_ok!(transfer(USD, 5));
		roll_to(day(7));
		assert_noop!(transfer(USD, 10), Error::<Test>::LimitReached);
		assert_ok!(transfer(USD, 5));
	});
}

#[test]
fn a_breaker_lane_trips_and_only_the_reset_origin_resets_it() {
	new_test_ext().execute_with(|| {
		// Given: trips once 80 of the 100 per 10 blocks are used.
		let breaker = Mode::Breaker { trip_at: Perbill::from_percent(80) };
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(DOT),
			Some(limit(&[(100, 10)], breaker))
		));

		// When
		assert_ok!(transfer(DOT, 50));
		assert_ok!(transfer(DOT, 30));

		// Then
		System::assert_last_event(Event::Tripped { lane: *lane(DOT) }.into());
		assert_noop!(transfer(DOT, 1), Error::<Test>::Tripped);

		// Then: it stays tripped after the window has recovered.
		roll_to(1_000);
		assert_noop!(transfer(DOT, 1), Error::<Test>::Tripped);

		// Then: only the reset origin can reset it.
		assert_noop!(
			FlowLimiter::reset(RuntimeOrigin::root(), lane(DOT)),
			DispatchError::BadOrigin
		);
		assert_ok!(FlowLimiter::reset(RuntimeOrigin::signed(RESETTER), lane(DOT)));
		System::assert_last_event(Event::Reset { lane: *lane(DOT) }.into());
		assert_ok!(transfer(DOT, 79));
	});
}

#[test]
fn a_refused_transfer_does_not_trip_a_breaker() {
	new_test_ext().execute_with(|| {
		// Given
		let breaker = Mode::Breaker { trip_at: Perbill::from_percent(80) };
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(DOT),
			Some(limit(&[(100, 10)], breaker))
		));

		// When: too much at once.
		assert_noop!(transfer(DOT, 101), Error::<Test>::LimitReached);

		// Then: nothing went through, so it did not trip.
		assert_ok!(transfer(DOT, 79));
	});
}

#[test]
fn set_limit_checks_its_input() {
	new_test_ext().execute_with(|| {
		assert_noop!(
			FlowLimiter::set_limit(RuntimeOrigin::signed(RESETTER), lane(DOT), None),
			DispatchError::BadOrigin
		);
		assert_noop!(
			FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), Some(limit(&[], Mode::Leaky))),
			Error::<Test>::NoWindows
		);
		assert_noop!(
			FlowLimiter::set_limit(
				RuntimeOrigin::root(),
				lane(DOT),
				Some(limit(&[(1, 0)], Mode::Leaky))
			),
			Error::<Test>::ZeroWindow
		);
		// 100 per 70 blocks never refuses what 10 per 10 blocks lets through.
		assert_noop!(
			FlowLimiter::set_limit(
				RuntimeOrigin::root(),
				lane(DOT),
				Some(limit(&[(10, 10), (100, 70)], Mode::Leaky))
			),
			Error::<Test>::RedundantWindow
		);
		assert_noop!(
			FlowLimiter::reset(RuntimeOrigin::signed(RESETTER), lane(DOT)),
			Error::<Test>::NoLimit
		);
	});
}

#[test]
fn removing_a_limit_stops_limiting() {
	new_test_ext().execute_with(|| {
		// Given: a closed lane.
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(DOT),
			Some(limit(&[(0, 10)], Mode::Leaky))
		));
		assert_noop!(transfer(DOT, 1), Error::<Test>::LimitReached);

		// When
		assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), None));

		// Then
		assert_ok!(transfer(DOT, 1_000));
	});
}
