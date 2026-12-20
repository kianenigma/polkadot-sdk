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

//! Tests of the math of [`LaneState`].

use crate::{LaneState, Limit};

type State = LaneState<u128, u32>;

fn lane(cap: u128, window: u32) -> State {
	State::new(Limit { cap, window }, 0)
}

#[test]
fn fills_up_to_cap_and_no_further() {
	// Given
	let mut state = lane(100, 10);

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
	let mut state = lane(100, 10);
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
	let mut state = lane(10, 3);
	assert_eq!(state.try_note(0, 10), Ok(()));

	// Then: 3.33 and 6.67 came back.
	assert_eq!(state.used(1), 7);
	assert_eq!(state.used(2), 4);
	assert_eq!(state.used(3), 0);
}

#[test]
fn rounding_does_not_add_up_when_used_every_block() {
	// Given: less than one unit comes back per block.
	let mut state = lane(10, 1_000);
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
	let mut state = lane(cap, window);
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

		let mut state = lane(cap, window);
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
	let mut state = lane(u128::MAX, 1);

	// When
	assert_eq!(state.try_note(0, u128::MAX), Ok(()));

	// Then
	assert_eq!(state.try_note(0, 1), Err(()));
	assert_eq!(state.used(u32::MAX), 0);
	assert_eq!(state.try_note(u32::MAX, u128::MAX), Ok(()));

	// Given: `noted` cannot hold the second note, so the lane starts counting from block 1.
	let mut state = lane(u128::MAX, 2);
	assert_eq!(state.try_note(0, u128::MAX), Ok(()));

	// When
	assert_eq!(state.try_note(1, u128::MAX / 2), Ok(()));

	// Then
	assert_eq!(state.used(1), u128::MAX);
	assert_eq!(state.used(3), 0);
}

#[test]
fn a_new_limit_keeps_what_is_in_use() {
	// Given
	let mut state = lane(100, 10);
	assert_eq!(state.try_note(0, 100), Ok(()));

	// When: half is back, and the cap is lowered below what is in use.
	state.set_limit(5, Limit { cap: 20, window: 10 });

	// Then: nothing passes until what is in use is below the new cap.
	assert_eq!(state.used(5), 50);
	assert_eq!(state.try_note(5, 1), Err(()));
	assert_eq!(state.used(20), 20);
	assert_eq!(state.try_note(20, 1), Err(()));
	assert_eq!(state.try_note(21, 1), Ok(()));
}

#[test]
fn a_block_number_that_goes_back_gives_nothing_back() {
	// Given
	let mut state = lane(100, 10);
	assert_eq!(state.try_note(50, 100), Ok(()));

	// Then
	assert_eq!(state.used(40), 100);
}
