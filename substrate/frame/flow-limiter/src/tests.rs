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

use crate::{
	mock::*, Error, Event, LaneLimit, LaneState, Lanes, Limit, Mode, ParkRefused, Parked,
	ParkedInfoOf, Released, WindowState, MIN_COUNTED_BYTES,
};
use codec::Encode;
use frame_support::{
	assert_noop, assert_ok,
	dispatch::GetDispatchInfo,
	traits::{ConstU32, EnqueueMessage, Hooks, ProcessMessage, QueueFootprintQuery},
	weights::{Weight, WeightMeter},
	BoundedVec,
};
use pallet_transfers::{FlowLane, Transferred};
use sp_runtime::{DispatchError, DispatchResult, Perbill};

const DOT: AssetId = 0;
const USD: AssetId = 1;

fn lane(asset: AssetId) -> Box<RuntimeFlowLane> {
	Box::new(FlowLane::Transfer(asset).into())
}

fn limit(windows: &[(Balance, u64)], mode: Mode) -> LaneLimit<Balance, u64, ConstU32<3>> {
	let windows = windows.iter().map(|&(cap, window)| Limit { cap, window }).collect::<Vec<_>>();
	LaneLimit { windows: BoundedVec::truncate_from(windows), mode }
}

fn transfer(asset: AssetId, amount: Balance) -> DispatchResult {
	Transfers::transfer(RuntimeOrigin::signed(1), asset, amount)
}

fn transfer_call(asset: AssetId, amount: Balance) -> RuntimeCall {
	pallet_transfers::Call::transfer { asset, amount }.into()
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
fn a_refusal_without_the_extension_does_not_trip_a_breaker() {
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

/// Set a breaker limit of 100 per 10 blocks that trips at 80 on both assets.
fn set_breakers() {
	let breaker = limit(&[(100, 10)], Mode::Breaker { trip_at: Perbill::from_percent(80) });
	assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), Some(breaker.clone())));
	assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(USD), Some(breaker)));
}

#[test]
fn a_refused_extrinsic_trips_a_breaker() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();
		assert_ok!(extrinsic(transfer_call(DOT, 10)));

		// When: this is more than what is left.
		assert_eq!(extrinsic(transfer_call(DOT, 91)), Err(Error::<Test>::LimitReached.into()));

		// Then: nothing moved, and the lane is tripped.
		assert_eq!(Transferred::<Test>::get(DOT), 10);
		assert_eq!(FlowLimiter::used(*lane(DOT)), Some(vec![10]));
		System::assert_last_event(Event::Tripped { lane: *lane(DOT) }.into());
		assert_eq!(extrinsic(transfer_call(DOT, 1)), Err(Error::<Test>::Tripped.into()));

		// Then: the other lane is not.
		assert_ok!(extrinsic(transfer_call(USD, 1)));

		// When
		assert_ok!(FlowLimiter::reset(RuntimeOrigin::signed(RESETTER), lane(DOT)));

		// Then
		assert_ok!(extrinsic(transfer_call(DOT, 1)));
	});
}

#[test]
fn a_refusal_in_a_nested_call_trips_a_breaker() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();

		// When: the extrinsic itself succeeds.
		assert_ok!(extrinsic(
			pallet_utility::Call::<Test>::force_batch {
				calls: vec![transfer_call(DOT, 101).into(), transfer_call(USD, 5).into()],
			}
			.into()
		));

		// Then
		assert!(stored(DOT).tripped);
		assert!(!stored(USD).tripped);
		assert_eq!(Transferred::<Test>::get(USD), 5);
	});
}

#[test]
fn a_refused_extrinsic_does_not_trip_a_leaky_lane() {
	new_test_ext().execute_with(|| {
		// Given
		assert_ok!(FlowLimiter::set_limit(
			RuntimeOrigin::root(),
			lane(DOT),
			Some(limit(&[(100, 10)], Mode::Leaky))
		));

		// When
		assert_eq!(extrinsic(transfer_call(DOT, 101)), Err(Error::<Test>::LimitReached.into()));

		// Then
		assert_ok!(extrinsic(transfer_call(DOT, 100)));
	});
}

/// Authoring runs every extrinsic in a new runtime instance and importing does not, so what one
/// leaves in memory must not change what the next does.
#[test]
fn a_refusal_outside_of_an_extrinsic_is_not_picked_up_by_the_next_one() {
	new_test_ext().execute_with(|| {
		// Given: a refusal in a hook, say, that nobody watched.
		set_breakers();
		assert_noop!(transfer(DOT, 101), Error::<Test>::LimitReached);

		// When
		assert_ok!(extrinsic(transfer_call(USD, 1)));

		// Then
		assert!(!stored(DOT).tripped);
	});
}

#[test]
fn a_trip_is_not_lost_when_the_same_call_is_refused_later() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();

		// When: the first transfer trips the lane, and the second is refused because of that. Both
		// are rolled back, and the trip with them.
		let batch = pallet_utility::Call::<Test>::batch_all {
			calls: vec![transfer_call(DOT, 80).into(), transfer_call(DOT, 1_000).into()],
		};
		assert_eq!(extrinsic(batch.into()), Err(Error::<Test>::Tripped.into()));

		// Then
		assert_eq!(Transferred::<Test>::get(DOT), 0);
		assert!(stored(DOT).tripped);
	});
}

#[test]
fn a_transfer_on_behalf_of_others_never_trips_a_breaker() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();
		let transfer = |amount| pallet_transfers::Call::transfer_of_others { asset: DOT, amount };

		// When
		assert_eq!(extrinsic(transfer(101).into()), Err(Error::<Test>::LimitReached.into()));

		// Then: it is limited like any other transfer, but does not trip the lane.
		assert!(!stored(DOT).tripped);
		assert_ok!(extrinsic(transfer(60).into()));
		assert_eq!(FlowLimiter::used(*lane(DOT)), Some(vec![60]));

		// When: it fits, and would trip the lane at 80.
		assert_eq!(extrinsic(transfer(20).into()), Err(Error::<Test>::LimitReached.into()));

		// Then: only a transfer of one's own can do that.
		assert!(!stored(DOT).tripped);
		assert_ok!(extrinsic(transfer_call(DOT, 20)));
		assert!(stored(DOT).tripped);
	});
}

#[test]
fn a_tripped_lane_opens_when_it_becomes_leaky() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();
		assert_ok!(transfer(DOT, 80));
		assert_noop!(transfer(DOT, 1), Error::<Test>::Tripped);

		// When
		let leaky = limit(&[(100, 10)], Mode::Leaky);
		assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), Some(leaky)));

		// Then: what is in use is kept.
		assert_ok!(transfer(DOT, 20));
		assert_noop!(transfer(DOT, 1), Error::<Test>::LimitReached);
	});
}

/// The chains that send messages.
const HYDRATION: ChainId = 1;
const MOONBEAM: ChainId = 2;

/// Receive a message from `chain` that makes `call`.
fn receive(chain: ChainId, call: RuntimeCall) {
	MessageQueue::enqueue_message(call.encode().as_slice().try_into().unwrap(), chain);
}

/// Process all messages as far as possible, as over a block.
fn process_messages() {
	FlowLimiter::on_poll(System::block_number(), &mut WeightMeter::new());
	MessageQueue::on_initialize(System::block_number());
}

fn release(chain: ChainId) -> DispatchResult {
	FlowLimiter::release(RuntimeOrigin::signed(RESETTER), Box::new(chain))
}

#[test]
fn a_refused_message_is_parked_until_it_is_released() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();
		receive(HYDRATION, transfer_call(DOT, 30));
		receive(HYDRATION, transfer_call(DOT, 71));
		receive(HYDRATION, transfer_call(USD, 5));
		receive(MOONBEAM, transfer_call(DOT, 1));

		// When
		process_messages();

		// Then: the first message that does not fit trips the lane. It and those after it that use
		// the same lane are parked, and others are not held up.
		assert_eq!((Transferred::<Test>::get(DOT), Transferred::<Test>::get(USD)), (30, 5));
		assert!(stored(DOT).tripped);
		assert_eq!(Parked::<Test>::iter_key_prefix(HYDRATION).collect::<Vec<_>>(), vec![0]);
		assert_eq!(Parked::<Test>::iter_key_prefix(MOONBEAM).collect::<Vec<_>>(), vec![0]);
		assert_eq!(MessageQueue::footprint(HYDRATION).storage.count, 0);

		// When: a message is released too early.
		assert_ok!(release(HYDRATION));
		process_messages();

		// Then: it is parked again, as a new one.
		assert_eq!(Parked::<Test>::iter_key_prefix(HYDRATION).collect::<Vec<_>>(), vec![1]);
		assert_noop!(release(3), Error::<Test>::NotParked);

		// When: someone else tries.
		assert_noop!(
			FlowLimiter::release(RuntimeOrigin::signed(1), Box::new(HYDRATION)),
			DispatchError::BadOrigin
		);

		// When: the lane is reset first.
		assert_ok!(FlowLimiter::reset(RuntimeOrigin::signed(RESETTER), lane(DOT)));
		assert_ok!(release(HYDRATION));
		assert_ok!(release(MOONBEAM));
		process_messages();

		// Then
		assert_eq!(Transferred::<Test>::get(DOT), 30 + 71 + 1);
		assert_eq!(Parked::<Test>::iter().count(), 0);
		assert_eq!(ParkedInfoOf::<Test>::get(HYDRATION).count, 0);
	});
}

#[test]
fn a_message_that_only_fails_is_not_parked() {
	new_test_ext().execute_with(|| {
		// Given
		set_breakers();

		// When: its call fails for another reason, or succeeds.
		receive(HYDRATION, frame_system::Call::set_heap_pages { pages: 1 }.into());
		receive(HYDRATION, transfer_call(DOT, 10));
		process_messages();

		// Then
		assert_eq!(Parked::<Test>::iter().count(), 0);
		assert_eq!(Transferred::<Test>::get(DOT), 10);
	});
}

#[test]
fn a_queue_stops_when_there_is_no_room_for_its_messages() {
	new_test_ext().execute_with(|| {
		// Given: room for 2 small messages of each chain.
		set_breakers();
		MaxParkedBytes::set(2 * MIN_COUNTED_BYTES);

		// When: 2 of one chain are refused, before others that would not be.
		receive(HYDRATION, transfer_call(DOT, 101));
		receive(HYDRATION, transfer_call(DOT, 2));
		receive(HYDRATION, transfer_call(USD, 3));
		receive(HYDRATION, transfer_call(USD, 4));
		receive(MOONBEAM, transfer_call(USD, 5));
		process_messages();
		process_messages();

		// Then: the others wait in the queue, and those of other chains do not.
		assert_eq!(Parked::<Test>::iter_prefix(HYDRATION).count(), 2);
		assert_eq!(MessageQueue::footprint(HYDRATION).storage.count, 2);
		assert_eq!(Transferred::<Test>::get(USD), 5);

		// When: one is discarded for good, which the reset origin cannot do.
		let chain = Box::new(HYDRATION);
		assert_noop!(
			FlowLimiter::discard(RuntimeOrigin::signed(RESETTER), chain.clone(), 0),
			DispatchError::BadOrigin
		);
		assert_ok!(FlowLimiter::discard(RuntimeOrigin::root(), chain.clone(), 0));
		assert_noop!(
			FlowLimiter::discard(RuntimeOrigin::root(), chain, 0),
			Error::<Test>::NotParked
		);
		process_messages();

		// Then: the queue continues, and nothing else was lost.
		assert_eq!(MessageQueue::footprint(HYDRATION).storage.count, 0);
		assert_eq!(Transferred::<Test>::get(USD), 12);
		assert_ok!(FlowLimiter::reset(RuntimeOrigin::signed(RESETTER), lane(DOT)));
		assert_ok!(release(HYDRATION));
		process_messages();
		assert_eq!(Transferred::<Test>::get(DOT), 2);
		assert_eq!(ParkedInfoOf::<Test>::get(HYDRATION).bytes, 0);
	});
}

/// What `on_poll` needs to put one message back in the queue, but not two.
const WEIGHT_FOR_ONE: Weight = Weight::from_parts(4 * 800_000_000, u64::MAX);

#[test]
fn released_messages_go_back_as_far_as_there_is_weight() {
	new_test_ext().execute_with(|| {
		// Given: three messages that no longer have a reason to wait, one of them discarded.
		set_breakers();
		receive(HYDRATION, transfer_call(DOT, 101));
		receive(HYDRATION, transfer_call(DOT, 2));
		receive(HYDRATION, transfer_call(DOT, 3));
		process_messages();
		assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), None));
		assert_ok!(FlowLimiter::discard(RuntimeOrigin::root(), Box::new(HYDRATION), 1));

		// When: all are released.
		assert_ok!(release(HYDRATION));

		// Then: nothing happens without weight.
		FlowLimiter::on_poll(1, &mut WeightMeter::with_limit(Weight::zero()));
		assert_eq!(Released::<Test>::get().into_inner(), vec![(HYDRATION, 0, 3)]);

		// Then: with weight for one at a time, they go back one at a time. The discarded one is
		// skipped.
		FlowLimiter::on_poll(1, &mut WeightMeter::with_limit(WEIGHT_FOR_ONE));
		assert_eq!(MessageQueue::footprint(HYDRATION).storage.count, 1);
		assert_eq!(Released::<Test>::get().into_inner(), vec![(HYDRATION, 2, 3)]);
		FlowLimiter::on_poll(2, &mut WeightMeter::with_limit(WEIGHT_FOR_ONE));
		assert_eq!(MessageQueue::footprint(HYDRATION).storage.count, 2);
		assert_eq!(Released::<Test>::get().into_inner(), vec![]);
		process_messages();
		assert_eq!(Transferred::<Test>::get(DOT), 104);
	});
}

/// A transfer of DOT that takes a page of the queue.
fn big_transfer(amount: Balance) -> RuntimeCall {
	let remark = frame_system::Call::remark { remark: vec![0; 600] };
	pallet_utility::Call::batch_all {
		calls: vec![RuntimeCall::from(remark).into(), transfer_call(DOT, amount).into()],
	}
	.into()
}

#[test]
fn released_messages_do_not_make_a_queue_long() {
	new_test_ext().execute_with(|| {
		// Given: 5 parked messages that take a page of the queue each, and one of another chain.
		set_breakers();
		receive(HYDRATION, big_transfer(101));
		for _ in 0..4 {
			receive(HYDRATION, big_transfer(1));
		}
		receive(MOONBEAM, transfer_call(DOT, 1));
		process_messages();
		assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), None));

		// When: all are released, and the queue does not get to process any.
		assert_ok!(release(HYDRATION));
		assert_ok!(release(MOONBEAM));
		FlowLimiter::on_poll(1, &mut WeightMeter::new());
		FlowLimiter::on_poll(2, &mut WeightMeter::new());

		// Then: only two pages are in the queue, and the other chain is not held up.
		assert_eq!(MessageQueue::footprint(HYDRATION).ready_pages, 2);
		assert_eq!(MessageQueue::footprint(MOONBEAM).ready_pages, 1);
		assert_eq!(Released::<Test>::get().into_inner(), vec![(HYDRATION, 2, 5)]);

		// When: the next one is discarded. Then it is skipped, however long the queue is.
		assert_ok!(FlowLimiter::discard(RuntimeOrigin::root(), Box::new(HYDRATION), 2));
		FlowLimiter::on_poll(3, &mut WeightMeter::new());
		assert_eq!(Released::<Test>::get().into_inner(), vec![(HYDRATION, 3, 5)]);

		// When: the queue gets to process them. Then the others follow.
		process_messages();
		process_messages();
		process_messages();
		assert_eq!(Transferred::<Test>::get(DOT), 101 + 3 + 1);
	});
}

#[test]
fn chains_take_turns_when_their_messages_go_back() {
	new_test_ext().execute_with(|| {
		// Given: two chains whose messages are released, the one with more of them first.
		set_breakers();
		receive(HYDRATION, transfer_call(DOT, 101));
		receive(HYDRATION, transfer_call(DOT, 1));
		receive(HYDRATION, transfer_call(DOT, 1));
		receive(MOONBEAM, transfer_call(DOT, 1));
		process_messages();
		assert_ok!(release(HYDRATION));
		assert_ok!(release(MOONBEAM));

		// When: there is weight for one message in each of two blocks.
		FlowLimiter::on_poll(1, &mut WeightMeter::with_limit(WEIGHT_FOR_ONE));
		FlowLimiter::on_poll(2, &mut WeightMeter::with_limit(WEIGHT_FOR_ONE));

		// Then
		assert_eq!(MessageQueue::footprint(HYDRATION).storage.count, 1);
		assert_eq!(MessageQueue::footprint(MOONBEAM).storage.count, 1);
	});
}

#[test]
fn a_full_origin_can_be_released_however_long_its_queue_is() {
	new_test_ext().execute_with(|| {
		// Given: all the room is taken, and three more messages wait, a page of the queue each.
		set_breakers();
		MaxParkedBytes::set(4 * MIN_COUNTED_BYTES);
		receive(HYDRATION, big_transfer(101));
		for _ in 0..6 {
			receive(HYDRATION, big_transfer(1));
		}
		process_messages();
		assert_eq!(ParkedInfoOf::<Test>::get(HYDRATION).count, 4);
		assert_eq!(MessageQueue::footprint(HYDRATION).ready_pages, 3);

		// When: they are released, but the lane was not reset.
		assert_ok!(release(HYDRATION));

		// Then: there is room again at once, so the queue goes on, and gets shorter. The released
		// messages wait for that.
		process_messages();
		assert_eq!(ParkedInfoOf::<Test>::get(HYDRATION).count, 3);
		assert_eq!(MessageQueue::footprint(HYDRATION).ready_pages, 0);
		assert_eq!(Released::<Test>::get().into_inner(), vec![(HYDRATION, 0, 4)]);

		// When: a second release follows, now without a limit.
		assert_ok!(FlowLimiter::set_limit(RuntimeOrigin::root(), lane(DOT), None));
		assert_ok!(release(HYDRATION));
		assert_eq!(Released::<Test>::get().into_inner(), vec![(HYDRATION, 0, 7)]);
		for _ in 0..4 {
			process_messages();
		}

		// Then: everything went through.
		assert_eq!(Transferred::<Test>::get(DOT), 101 + 6);
	});
}

/// The queue only sets a message aside if it needs more weight than there can ever be.
#[test]
fn a_message_can_use_all_the_weight_there_is() {
	new_test_ext().execute_with(|| {
		let call: RuntimeCall = big_transfer(1);
		let weight = call.get_dispatch_info().call_weight;
		assert_ne!(weight, Weight::zero());

		assert_eq!(
			ParkRefused::<Test, CallProcessor>::process_message(
				&call.encode(),
				HYDRATION,
				&mut WeightMeter::with_limit(weight),
				&mut [0; 32],
			),
			Ok(true)
		);
	});
}

/// Otherwise they could do it with hardly any funds, and again after every reset, since it is all
/// rolled back.
#[test]
fn a_caller_cannot_trip_a_breaker_with_what_others_move() {
	new_test_ext().execute_with(|| {
		let batch_all = |calls: [RuntimeCall; 2]| -> RuntimeCall {
			pallet_utility::Call::batch_all { calls: calls.map(Into::into).into() }.into()
		};

		// Given: the queue set a message aside for its weight. It takes up most of the lane.
		set_breakers();
		receive(HYDRATION, transfer_call(DOT, 70));
		ServiceWeight::set(Some((TRANSFER_WEIGHT / 2).set_proof_size(u64::MAX)));
		process_messages();
		let execute = pallet_message_queue::Call::execute_overweight {
			message_origin: HYDRATION,
			page: 0,
			index: 0,
			weight_limit: Weight::MAX,
		};

		// When: someone executes it, and their own transfer does not fit on top of it.
		let result = extrinsic(batch_all([execute.into(), transfer_call(DOT, 31)]));

		// Then
		assert_eq!(result, Err(Error::<Test>::LimitReached.into()));
		assert!(!stored(DOT).tripped);

		// When: the same with a transaction of someone else.
		let submit = |amount| pallet_transfers::Call::submit_transfer { asset: DOT, amount };
		let result = extrinsic(batch_all([submit(70).into(), transfer_call(DOT, 31)]));

		// Then
		assert_eq!(result, Err(Error::<Test>::LimitReached.into()));
		assert!(!stored(DOT).tripped);

		// When: the same with a transfer on behalf of someone else.
		let on_behalf = pallet_transfers::Call::transfer_of_others { asset: DOT, amount: 70 };
		let result = extrinsic(batch_all([on_behalf.into(), transfer_call(DOT, 31)]));

		// Then
		assert_eq!(result, Err(Error::<Test>::LimitReached.into()));
		assert!(!stored(DOT).tripped);

		// When: the same in a message.
		receive(MOONBEAM, batch_all([submit(70).into(), transfer_call(DOT, 31)]));
		ServiceWeight::set(Some(Weight::MAX));
		process_messages();

		// Then: it is parked like any other.
		assert_eq!(ParkedInfoOf::<Test>::get(MOONBEAM).count, 1);
		assert!(!stored(DOT).tripped);

		// When: the other transaction is refused itself. Then it does trip the lane.
		assert_ok!(extrinsic(submit(101).into()));
		assert!(stored(DOT).tripped);
	});
}
