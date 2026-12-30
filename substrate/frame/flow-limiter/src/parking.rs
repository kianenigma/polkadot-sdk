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

//! Parks messages from other chains that go over a limit.

use crate::{refusals, Config, Pallet};
use core::marker::PhantomData;
use frame_support::{
	storage::{with_transaction, TransactionOutcome},
	traits::{Get, ProcessMessage, ProcessMessageError},
	weights::WeightMeter,
};
use sp_runtime::DispatchError;

/// Wraps the message processor `Inner`, and parks every message during which a note is refused.
///
/// A message from another chain cannot simply fail: the sending chain has already burned or
/// released its side, so the funds would be stranded. Instead, everything the message did is rolled
/// back, breaker lanes that refused it are tripped, and it is kept in [`crate::Parked`] until
/// [`Pallet::release`] puts it back in the queue.
///
/// Messages are not left in the queue because anyone can execute or remove those that a queue sets
/// aside: executing one lets them choose the state it runs in, such as the price in a pool it swaps
/// in, and removing one loses it for good.
///
/// ## When there is no room left
///
/// The messages of an origin can take [`Config::MaxParkedBytes`]. If the next one might not fit,
/// its queue stops at that message, and everything behind it waits, whichever lanes it uses.
/// This is checked before the message is processed, since a refused one would have to stay in the
/// queue and be processed again and again. Other queues are not affected.
///
/// The queue continues once the parked messages are released. Resetting the lane alone does not
/// make room. While a lane is closed, ordinary messages fill the room too, and not only those that
/// someone sends for that.
///
/// ## What it costs
///
/// The rollback includes the fee that the message paid here for its execution. So a message that
/// ends in a refusal is executed for free, as long as there is room. Its sender can bring that
/// about even if the lane is empty, with one that moves the same funds around until it is full.
/// With room for 4 MiB, for example, that is up to 4096 messages, each of which can take as much
/// weight as the queue allows for one.
///
/// ## Messages that are executed by hand
///
/// Anyone can execute a message that the queue set aside for its weight, in an extrinsic. If it is
/// refused, it is parked and its lanes trip like in any other case. They do so only once, since it
/// is no longer in the queue then. If the extrinsic fails for another reason, both are rolled back,
/// and [`crate::TripOnRefusal`] does not trip the lanes either, as whoever executes a message does
/// not need to have any of its funds.
pub struct ParkRefused<T, Inner>(PhantomData<(T, Inner)>);

impl<T: Config, Inner: ProcessMessage<Origin = T::MessageOrigin>> ProcessMessage
	for ParkRefused<T, Inner>
{
	type Origin = T::MessageOrigin;

	fn process_message(
		message: &[u8],
		origin: Self::Origin,
		meter: &mut WeightMeter,
		id: &mut [u8; 32],
	) -> Result<bool, ProcessMessageError> {
		// Nothing may be taken from `meter` before `Inner` has run. The queue only sets a message
		// aside if it needs more weight than there can ever be. One that needs exactly that much
		// would otherwise never run, and never be set aside either, and block its queue.
		let checked_room = T::DbWeight::get().reads(1);
		if !Pallet::<T>::can_park(message, &origin) {
			let _ = meter.try_consume(checked_room);
			return Err(ProcessMessageError::Yield);
		}

		let outer = refusals::start();
		let result = with_transaction(|| {
			let result = Inner::process_message(message, origin.clone(), meter, id);
			if refusals::any() {
				TransactionOutcome::Rollback(Ok::<_, DispatchError>(result))
			} else {
				TransactionOutcome::Commit(Ok(result))
			}
		});
		let refused = refusals::finish(outer);
		let _ = meter.try_consume(checked_room);
		if refused.lanes.is_empty() {
			// The outer error means that there are too many nested transactions.
			return result.unwrap_or(Err(ProcessMessageError::StackLimitReached));
		}

		let lanes = Pallet::<T>::trip(refused);
		Pallet::<T>::park(message, origin, *id, lanes);
		// If this does not fit in the meter it is not charged, so that the message is parked
		// anyway.
		let _ = meter.try_consume(T::DbWeight::get().reads_writes(2, 3));
		Ok(false)
	}
}
