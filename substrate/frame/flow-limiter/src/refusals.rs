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

//! The lanes that refused a note, kept in memory.
//!
//! A refused note makes its caller fail, which rolls back everything the caller did to storage,
//! but not to memory. So the lane is remembered here, for code that runs after that rollback and
//! can act on it: [`crate::TripOnRefusal`] for extrinsics, and [`crate::ParkRefused`] for messages.
//!
//! ## Determinism
//!
//! Importing a block runs all of it in one instance of the runtime, so what is left in memory by
//! one extrinsic or hook is still there in the next. Authoring it runs every extrinsic in a new
//! instance, with empty memory. Acting on leftovers would thus give the two a different state. So
//! whoever acts on what is in here must call [`start`] first, and [`finish`] within the same
//! extrinsic or hook.

use alloc::{collections::BTreeSet, vec::Vec};
use core::cell::RefCell;

/// Encoded lanes, since a static cannot be generic over the lane type of the runtime. Ordered, so
/// that lanes are always tripped in the same order.
pub type EncodedLanes = BTreeSet<Vec<u8>>;

/// The refusals during an extrinsic or a message.
#[derive(Default)]
pub struct Refusals {
	/// The lanes that refused a note.
	pub lanes: EncodedLanes,
	/// Whether value of someone else may have been noted too. Then the refusals trip nothing.
	///
	/// It may be the reason for a refusal, and it is still there after the rollback. So if it was,
	/// someone could trip a lane with it again and again, and need hardly any funds of their own.
	/// This is the case for:
	/// - A note [on behalf](frame_support::traits::FlowLimit::note_on_behalf) of someone else.
	/// - Something that has its own [`Refusals`] and ran within this. In an extrinsic, that is a
	///   message that the caller executes, or a meta transaction. It trips lanes on its own.
	pub others_involved: bool,
}

#[cfg(feature = "std")]
std::thread_local! {
	static REFUSALS: RefCell<Refusals> =
		const { RefCell::new(Refusals { lanes: BTreeSet::new(), others_involved: false }) };
}

#[cfg(not(feature = "std"))]
static REFUSALS: SingleThreaded<RefCell<Refusals>> =
	SingleThreaded(RefCell::new(Refusals { lanes: BTreeSet::new(), others_involved: false }));

#[cfg(not(feature = "std"))]
struct SingleThreaded<T>(T);

// SAFETY: without `std` this is only compiled into the runtime, which has a single thread, so the
// value is never shared between threads.
#[cfg(not(feature = "std"))]
unsafe impl<T> Sync for SingleThreaded<T> {}

#[cfg(not(feature = "std"))]
impl<T> SingleThreaded<T> {
	fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
		f(&self.0)
	}
}

/// Remember that `lane` refused a note.
pub fn insert(lane: Vec<u8>) {
	REFUSALS.with(|refusals| refusals.borrow_mut().lanes.insert(lane));
}

/// Remember that value of someone else was noted, see [`Refusals::others_involved`].
pub fn set_others_involved() {
	REFUSALS.with(|refusals| refusals.borrow_mut().others_involved = true);
}

/// Whether any lane refused a note since [`start`].
pub fn any() -> bool {
	REFUSALS.with(|refusals| !refusals.borrow().lanes.is_empty())
}

/// Start to collect refusals. Returns what was in here before, for [`finish`].
///
/// Those are the refusals so far of an extrinsic that this runs in. If there is none they are
/// leftovers, which nobody acts on.
pub fn start() -> Refusals {
	REFUSALS.with(|refusals| refusals.take())
}

/// Take out the refusals since [`start`], and put back what that returned, which now has
/// [`Refusals::others_involved`] set.
pub fn finish(outer: Refusals) -> Refusals {
	REFUSALS.with(|refusals| refusals.replace(Refusals { others_involved: true, ..outer }))
}
