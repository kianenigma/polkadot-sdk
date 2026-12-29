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
/// from staking". The code that moves the value calls [`FlowLimit::note`] before doing so, and
/// stops if it returns an error.
///
/// Amounts are in the units of whatever flows through the lane. An implementation must never
/// convert between the units of different lanes.
///
/// A successful note is written to storage. Call it in the same transactional context as the move
/// it notes, so that if the move then fails, the note is rolled back with it. Otherwise value that
/// never moved still uses up the limit.
pub trait FlowLimit<Lane, Amount> {
	/// Note that `amount` is about to flow through `lane`.
	///
	/// Returns an error, and notes nothing, if this would take the lane over its limit. A lane
	/// without a limit accepts any amount.
	fn note(lane: Lane, amount: Amount) -> DispatchResult;
}

/// No limit on any lane.
impl<Lane, Amount> FlowLimit<Lane, Amount> for () {
	fn note(_: Lane, _: Amount) -> DispatchResult {
		Ok(())
	}
}
