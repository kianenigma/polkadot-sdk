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

use frame_support::derive_impl;

#[frame_support::pallet(dev_mode)]
pub mod pallet {
	use frame_support::pallet_prelude::*;

	#[pallet::pallet]
	pub struct Pallet<T, I = ()>(PhantomData<(T, I)>);

	#[pallet::config]
	pub trait Config<I: 'static = ()>: frame_system::Config {
		type AssetId: Parameter + MaxEncodedLen;
	}

	// No fields: counted, and `Copy` by default.
	#[pallet::composite_enum]
	pub enum HoldReason<I: 'static = ()> {
		Deposit,
	}

	// A field of a type that is `Copy`, so it can derive `Copy` for `RuntimeSlashReason`.
	#[pallet::composite_enum]
	#[derive(
		Copy, Clone, Eq, PartialEq, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
		Debug,
	)]
	pub enum SlashReason<I: 'static = ()> {
		Offence(u32),
	}

	// Generic over the pallet, with a field of an associated type.
	#[pallet::composite_enum]
	pub enum FlowLane<T: Config<I>, I: 'static = ()> {
		Mint(T::AssetId),
		Burn { asset: T::AssetId },
	}
}

pub type Block = frame_system::mocking::MockBlock<Runtime>;

#[derive_impl(frame_system::config_preludes::TestDefaultConfig as frame_system::DefaultConfig)]
impl frame_system::Config for Runtime {
	type Block = Block;
}

#[frame_support::runtime]
mod runtime {
	#[runtime::runtime]
	#[runtime::derive(
		RuntimeCall,
		RuntimeEvent,
		RuntimeOrigin,
		RuntimeError,
		RuntimeTask,
		RuntimeViewFunction,
		RuntimeHoldReason,
		RuntimeSlashReason,
		RuntimeFlowLane
	)]
	pub struct Runtime;

	#[runtime::pallet_index(0)]
	pub type System = frame_system;

	#[runtime::pallet_index(1)]
	pub type Pallet1 = pallet;

	#[runtime::pallet_index(2)]
	pub type Pallet2 = pallet<Instance2>;
}

impl pallet::Config for Runtime {
	type AssetId = u32;
}

impl pallet::Config<pallet::Instance2> for Runtime {
	type AssetId = u64;
}

fn main() {
	let _: RuntimeSlashReason = pallet::SlashReason::<()>::Offence(1).into();
	let _: RuntimeSlashReason = pallet::SlashReason::<pallet::Instance2>::Offence(2).into();
	let _: RuntimeFlowLane = pallet::FlowLane::<Runtime>::Mint(1).into();
	let _: RuntimeFlowLane = pallet::FlowLane::<Runtime, pallet::Instance2>::Burn { asset: 2 }.into();
}
