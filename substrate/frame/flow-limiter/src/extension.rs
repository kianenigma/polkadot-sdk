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

//! The transaction extension that trips breaker lanes on refused notes.

use crate::{
	refusals::{self, Refusals},
	Config, Pallet,
};
use codec::{Decode, DecodeWithMemTracking, Encode};
use core::marker::PhantomData;
use frame_support::{CloneNoBound, DebugNoBound, DefaultNoBound, EqNoBound, PartialEqNoBound};
use scale_info::TypeInfo;
use sp_runtime::{
	impl_tx_ext_default,
	traits::{DispatchInfoOf, DispatchOriginOf, PostDispatchInfoOf, TransactionExtension},
	transaction_validity::TransactionValidityError,
	DispatchResult, Weight,
};

/// Trips every [`Mode::Breaker`](crate::Mode::Breaker) lane that refused a note during the
/// extrinsic.
///
/// The refused note itself cannot do this, because the call it stopped is rolled back. This
/// extension runs around the call, outside of what is rolled back:
///
/// ```text
///  prepare        start to collect refusals
///  dispatch       T::FlowLimiter::note(lane, amount)  -> refused, `lane` is kept in memory
///                 the call fails, and its changes to storage are rolled back
///  post_dispatch  trip `lane`                         -> this is kept
/// ```
///
/// It looks at the refusals and not at the result of the extrinsic, so a refusal in a nested call
/// counts even if the extrinsic succeeds, for example in a `force_batch`.
///
/// It trips nothing if value of someone else was noted in the extrinsic, since that may be why
/// there was a refusal. This is the case if there was a successful
/// [`FlowLimit::note_on_behalf`](frame_support::traits::FlowLimit::note_on_behalf), or if the
/// caller executed a message from another chain or a meta transaction. Those two trip lanes on
/// their own. Otherwise the caller could let someone else's transfer fill a lane, have a tiny one
/// of their own refused, and roll back both, again and again.
///
/// This does not cover everyone who can act for others, see
/// [Stopping a lane on purpose](crate#stopping-a-lane-on-purpose).
///
/// The runtime adds this to its transaction extensions, and also to those of transactions that run
/// within another one. It adds nothing to the transaction or to what is signed. It comes last in
/// both, and those before it must not fail after the dispatch. Otherwise what it set aside is lost.
///
/// ## Weight
///
/// None of its own. Tripping a lane reads and writes it once, which is what a note that goes
/// through does. The call that was refused has paid for that, and did not do it.
#[derive(
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	CloneNoBound,
	PartialEqNoBound,
	EqNoBound,
	DefaultNoBound,
	DebugNoBound,
)]
#[scale_info(skip_type_params(T))]
pub struct TripOnRefusal<T: Config + Send + Sync>(PhantomData<T>);

impl<T: Config + Send + Sync> TripOnRefusal<T> {
	/// Create the extension.
	pub fn new() -> Self {
		Self::default()
	}
}

impl<T: Config + Send + Sync> TransactionExtension<T::RuntimeCall> for TripOnRefusal<T> {
	const IDENTIFIER: &'static str = "TripOnRefusal";
	type Implicit = ();
	type Val = ();
	/// What `refusals::start` returned.
	type Pre = Refusals;

	fn prepare(
		self,
		_val: Self::Val,
		_origin: &DispatchOriginOf<T::RuntimeCall>,
		_call: &T::RuntimeCall,
		_info: &DispatchInfoOf<T::RuntimeCall>,
		_len: usize,
	) -> Result<Self::Pre, TransactionValidityError> {
		Ok(refusals::start())
	}

	fn post_dispatch_details(
		outer: Self::Pre,
		_info: &DispatchInfoOf<T::RuntimeCall>,
		_post_info: &PostDispatchInfoOf<T::RuntimeCall>,
		_len: usize,
		_result: &DispatchResult,
	) -> Result<Weight, TransactionValidityError> {
		Pallet::<T>::trip(refusals::finish(outer));
		Ok(Weight::zero())
	}

	fn bare_validate_and_prepare(
		_call: &T::RuntimeCall,
		_info: &DispatchInfoOf<T::RuntimeCall>,
		_len: usize,
	) -> Result<(), TransactionValidityError> {
		refusals::start();
		Ok(())
	}

	fn bare_post_dispatch(
		_info: &DispatchInfoOf<T::RuntimeCall>,
		_post_info: &mut PostDispatchInfoOf<T::RuntimeCall>,
		_len: usize,
		_result: &DispatchResult,
	) -> Result<(), TransactionValidityError> {
		Pallet::<T>::trip(refusals::finish(Refusals::default()));
		Ok(())
	}

	impl_tx_ext_default!(T::RuntimeCall; weight validate);
}
