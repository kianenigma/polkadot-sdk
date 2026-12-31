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

//! A runtime with this pallet, a pallet that limits its asset transfers with it, and a queue of
//! messages that can make such transfers.

use crate::{self as pallet_flow_limiter, ParkRefused, TripOnRefusal};
use codec::Decode;
use frame_support::{
	derive_impl,
	dispatch::GetDispatchInfo,
	ord_parameter_types, parameter_types,
	traits::{ConstU32, ProcessMessage, ProcessMessageError},
	weights::{constants::RocksDbWeight, Weight, WeightMeter},
};
use frame_system::{EnsureRoot, EnsureSignedBy};
use sp_runtime::{
	traits::{DispatchTransaction, Dispatchable},
	BuildStorage, DispatchResult,
};

pub type AccountId = u64;
pub type Balance = u64;
pub type AssetId = u32;
/// The chain that a message comes from.
pub type ChainId = u32;

/// The account behind [`Config::ResetOrigin`](crate::Config::ResetOrigin).
pub const RESETTER: AccountId = 99;

/// The weight of a transfer.
pub const TRANSFER_WEIGHT: Weight = Weight::from_parts(10_000_000_000, 0);

/// A pallet that moves assets and limits how much of each asset can move.
#[frame_support::pallet(dev_mode)]
pub mod pallet_transfers {
	use super::{AssetId, Balance, TRANSFER_WEIGHT};
	use frame_support::{pallet_prelude::*, traits::FlowLimit};
	use frame_system::pallet_prelude::*;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config: frame_system::Config {
		type FlowLimiter: FlowLimit<FlowLane, Balance>;
	}

	/// One lane per asset.
	#[pallet::composite_enum]
	pub enum FlowLane {
		#[codec(index = 0)]
		Transfer(AssetId),
	}

	/// What was transferred of each asset.
	#[pallet::storage]
	pub type Transferred<T> = StorageMap<_, Twox64Concat, AssetId, Balance, ValueQuery>;

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		#[pallet::weight(TRANSFER_WEIGHT)]
		pub fn transfer(origin: OriginFor<T>, asset: AssetId, amount: Balance) -> DispatchResult {
			ensure_signed(origin)?;
			Transferred::<T>::mutate(asset, |total| *total += amount);
			T::FlowLimiter::note(FlowLane::Transfer(asset), amount)
		}

		/// A transfer of assets that do not belong to the caller.
		pub fn transfer_of_others(
			origin: OriginFor<T>,
			asset: AssetId,
			amount: Balance,
		) -> DispatchResult {
			ensure_signed(origin)?;
			Transferred::<T>::mutate(asset, |total| *total += amount);
			T::FlowLimiter::note_on_behalf(FlowLane::Transfer(asset), amount)
		}

		/// Submit a transfer that someone else signed. Like a meta transaction, this succeeds even
		/// if the transfer fails.
		pub fn submit_transfer(
			origin: OriginFor<T>,
			asset: AssetId,
			amount: Balance,
		) -> DispatchResult {
			ensure_signed(origin)?;
			let _ = super::extrinsic(Call::<super::Test>::transfer { asset, amount }.into());
			Ok(())
		}
	}
}

frame_support::construct_runtime!(
	pub enum Test {
		System: frame_system,
		FlowLimiter: pallet_flow_limiter,
		Transfers: pallet_transfers,
		Utility: pallet_utility,
		MessageQueue: pallet_message_queue,
	}
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = frame_system::mocking::MockBlock<Test>;
	type DbWeight = RocksDbWeight;
}

ord_parameter_types! {
	pub const Resetter: AccountId = RESETTER;
}

impl pallet_flow_limiter::Config for Test {
	type RuntimeFlowLane = RuntimeFlowLane;
	type Balance = Balance;
	type BlockNumberProvider = System;
	type MaxWindows = ConstU32<3>;
	type AdminOrigin = EnsureRoot<AccountId>;
	type ResetOrigin = EnsureSignedBy<Resetter, AccountId>;
	type MessageOrigin = ChainId;
	type MessageQueue = MessageQueue;
	type MaxParkedBytes = MaxParkedBytes;
}

impl pallet_transfers::Config for Test {
	type FlowLimiter = FlowLimiter;
}

/// Processes messages that are an encoded call. Like the processor of XCMs, it only starts if there
/// is enough weight, and only tells whether the call failed, and not why.
pub struct CallProcessor;
impl ProcessMessage for CallProcessor {
	type Origin = ChainId;

	fn process_message(
		message: &[u8],
		_: ChainId,
		meter: &mut WeightMeter,
		_: &mut [u8; 32],
	) -> Result<bool, ProcessMessageError> {
		let call =
			RuntimeCall::decode(&mut &message[..]).map_err(|_| ProcessMessageError::Corrupt)?;
		let weight = call.get_dispatch_info().call_weight;
		if meter.try_consume(weight).is_err() {
			return Err(ProcessMessageError::Overweight(weight));
		}
		Ok(call.dispatch(RuntimeOrigin::signed(1)).is_ok())
	}
}

parameter_types! {
	pub static MaxParkedBytes: u32 = 1024 * 1024;
	pub static ServiceWeight: Option<Weight> = Some(Weight::from_parts(1_000_000_000_000, u64::MAX));
}

impl pallet_message_queue::Config for Test {
	type RuntimeEvent = RuntimeEvent;
	type WeightInfo = ();
	type MessageProcessor = ParkRefused<Test, CallProcessor>;
	type Size = u32;
	type QueueChangeHandler = ();
	type QueuePausedQuery = ();
	type HeapSize = ConstU32<1024>;
	type MaxStale = ConstU32<1>;
	type ServiceWeight = ServiceWeight;
	type IdleMaxServiceWeight = ServiceWeight;
}

impl pallet_utility::Config for Test {
	type RuntimeEvent = RuntimeEvent;
	type RuntimeCall = RuntimeCall;
	type PalletsOrigin = OriginCaller;
	type WeightInfo = ();
}

/// Run `call` as an extrinsic of a runtime that has [`TripOnRefusal`].
pub fn extrinsic(call: RuntimeCall) -> DispatchResult {
	let info = call.get_dispatch_info();
	TripOnRefusal::<Test>::new()
		.dispatch_transaction(RuntimeOrigin::signed(1), call, &info, 0, 0)
		.expect("the extrinsic is valid")
		.map(|_| ())
		.map_err(|error| error.error)
}

pub fn new_test_ext() -> sp_io::TestExternalities {
	let storage = frame_system::GenesisConfig::<Test>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(storage);
	ext.execute_with(|| System::set_block_number(1));
	ext
}

pub fn roll_to(n: u64) {
	System::set_block_number(n);
}
