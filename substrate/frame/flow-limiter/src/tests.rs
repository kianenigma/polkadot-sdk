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

use crate::{mock::*, Error, Event, LaneLimit, Limit, Mode};
use frame_support::{assert_noop, assert_ok, BoundedVec};
use pallet_transfers::{FlowLane, Transferred};
use sp_runtime::{DispatchError, Perbill};

const DOT: AssetId = 0;
const USD: AssetId = 1;

fn lane(asset: AssetId) -> Box<RuntimeFlowLane> {
	Box::new(FlowLane::Transfer(asset).into())
}

fn limit(
	windows: &[(Balance, u64)],
	mode: Mode,
) -> LaneLimit<Balance, u64, frame_support::traits::ConstU32<3>> {
	let windows = windows.iter().map(|&(cap, window)| Limit { cap, window }).collect::<Vec<_>>();
	LaneLimit { windows: BoundedVec::truncate_from(windows), mode }
}

fn transfer(asset: AssetId, amount: Balance) -> sp_runtime::DispatchResult {
	Transfers::transfer(RuntimeOrigin::signed(1), asset, amount)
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

/// A pallet such as the PSM limits minting to 10k a day, 50k a week and 250k a month, with one
/// lane and one `note`. Here a day is 10 blocks and the amounts are in thousands.
///
/// Each window recovers continuously, so "50 a week" is at most 50 at once, and 50 more every
/// week as it comes back. Minting the daily maximum every day uses more than the week gives back,
/// so after a few days the week, not the day, is what limits.
#[test]
fn daily_weekly_and_monthly_limits_in_one_lane() {
	new_test_ext().execute_with(|| {
		// Given
		let windows = [(10, 10), (50, 70), (250, 300)];
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(USD),
			Some(limit(&windows, Mode::Leaky))
		));

		// When: the daily maximum is used up.
		assert_ok!(transfer(USD, 10));

		// Then: the day refuses more, however much the week and month allow.
		assert_noop!(transfer(USD, 1), Error::<Test>::LimitReached);

		// When: the daily maximum is used up on each of the next 14 days.
		for day in 1..15 {
			roll_to(1 + 10 * day);
			assert_ok!(transfer(USD, 10));
		}

		// Then: on day 15 the day is empty, but the week has only 7 left.
		roll_to(1 + 10 * 15);
		assert_eq!(Transferred::<Test>::get(USD), 150);
		assert_noop!(transfer(USD, 10), Error::<Test>::LimitReached);
		assert_ok!(transfer(USD, 7));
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
