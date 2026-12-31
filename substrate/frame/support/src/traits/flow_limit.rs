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

//! Types to limit how much value flows through a part of the runtime per unit of time.

use sp_runtime::DispatchResult;

/// Limits how much value can flow through a lane per unit of time.
///
/// A lane identifies one direction of one flow of value, such as "minting asset X" or "withdrawing
/// from staking". The code that moves the value calls [`FlowLimit::note`], and fails if it returns
/// an error.
///
/// Amounts are in the units of whatever flows through the lane. An implementation must never
/// convert between the units of different lanes.
///
/// ## Call it last
///
/// [`FlowLimit::note`] must be the last thing that can fail: after every check, and after the value
/// has moved. A refusal then always means that the limit is the only thing in the way, and never
/// that the caller asked for something it could not do anyway, such as moving funds it does not
/// have. An implementation may act on a refusal, for example by closing the lane for everyone, and
/// must be able to rely on this.
///
/// For the same reason, only call it if the caller moves what is theirs. If they move someone
/// else's value, as anyone can in some calls, use [`FlowLimit::note_on_behalf`].
///
/// ## Call it in a transactional context
///
/// Since the value has already moved when a note is refused, the caller must return the error from
/// a context that rolls back everything it did. The same goes for a successful note, which is
/// written to storage, if anything around it fails. Dispatchable calls are such a context. Hooks
/// and other code that runs outside of one need [`with_storage_layer`].
///
/// [`with_storage_layer`]: crate::storage::with_storage_layer
pub trait FlowLimit<Lane, Amount> {
	/// Note that `amount` flows through `lane`. Call it last, see [`FlowLimit`].
	///
	/// Returns an error, and notes nothing, if this would take the lane over its limit. A lane
	/// without a limit accepts any amount.
	fn note(lane: Lane, amount: Amount) -> DispatchResult;

	/// Like [`FlowLimit::note`], but for value that the caller moves for someone else.
	///
	/// The amount counts in the same way. But it can never close the lane: an amount that would is
	/// refused, and a refusal has no effect other than the error. Nor can it help the caller to
	/// close the lane with a little more of their own, if all of it is rolled back. Otherwise they
	/// could close it for free, since they have nothing at stake, and the value is still there
	/// afterwards for them to do it again.
	fn note_on_behalf(lane: Lane, amount: Amount) -> DispatchResult;
}

/// No limit on any lane.
impl<Lane, Amount> FlowLimit<Lane, Amount> for () {
	fn note(_: Lane, _: Amount) -> DispatchResult {
		Ok(())
	}

	fn note_on_behalf(_: Lane, _: Amount) -> DispatchResult {
		Ok(())
	}
}
