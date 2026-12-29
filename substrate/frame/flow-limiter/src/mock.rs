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

//! A runtime with this pallet and a pallet that limits its asset transfers with it.

use crate as pallet_flow_limiter;
use frame_support::{derive_impl, ord_parameter_types, traits::ConstU32};
use frame_system::{EnsureRoot, EnsureSignedBy};
use sp_runtime::BuildStorage;

pub type AccountId = u64;
pub type Balance = u64;
pub type AssetId = u32;

/// The account behind [`Config::ResetOrigin`](crate::Config::ResetOrigin).
pub const RESETTER: AccountId = 99;

/// A pallet that moves assets and limits how much of each asset can move.
#[frame_support::pallet(dev_mode)]
pub mod pallet_transfers {
	use super::{AssetId, Balance};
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
		pub fn transfer(origin: OriginFor<T>, asset: AssetId, amount: Balance) -> DispatchResult {
			ensure_signed(origin)?;
			T::FlowLimiter::note(FlowLane::Transfer(asset), amount)?;
			Transferred::<T>::mutate(asset, |total| *total += amount);
			Ok(())
		}
	}
}

frame_support::construct_runtime!(
	pub enum Test {
		System: frame_system,
		FlowLimiter: pallet_flow_limiter,
		Transfers: pallet_transfers,
	}
);

#[derive_impl(frame_system::config_preludes::TestDefaultConfig)]
impl frame_system::Config for Test {
	type Block = frame_system::mocking::MockBlock<Test>;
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
}

impl pallet_transfers::Config for Test {
	type FlowLimiter = FlowLimiter;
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
