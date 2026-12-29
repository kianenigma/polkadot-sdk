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

//! Naming the references of accounts that were stored before references had names.
//!
//! These accounts have three numbers, [`UnnamedCounts`]. **All code that knows about them is in
//! this module**, and it can be deleted together with [`StoredReferences::Unnamed`] once no such
//! account is left.
//!
//! The function `Pallet::name_references` turns the numbers into names. It starts with the reasons
//! of this pallet, [`ReferenceReason`], which mean "nobody knows why". Then it asks each pallet in
//! [`Config::ReferenceNaming`] which references it has placed on the account, and each answer
//! replaces one of the unknown ones. If a pallet should have a reference but none is left, then it
//! was lost, and gets added. What nobody claims stays, so an account is never deleted by mistake.
//!
//! This happens in two ways:
//!
//! - Whenever the references of an account are read, and it is stored the next time that they are
//!   changed. A signed transaction changes the balance of its sender, so this includes the sender.
//! - By [`Pallet::poke_account`], for any account and by anyone. It takes hints about what cannot
//!   be found by the account alone, such as which assets it has.

use crate::{
	references::{ReasonOf, References, StoredReferences},
	Account, Config, Pallet, ReferenceReason,
};
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use core::fmt::Debug;
use frame_support::{
	defensive,
	traits::{AccountReference, ReferenceKind},
	DefaultNoBound,
};
use scale_info::TypeInfo;

/// The number of references to an account that was stored before they had names.
#[derive(
	Clone,
	Eq,
	PartialEq,
	Default,
	Debug,
	Encode,
	Decode,
	DecodeWithMemTracking,
	TypeInfo,
	MaxEncodedLen,
)]
pub struct UnnamedCounts {
	/// How many rely on the account.
	pub consumers: u32,
	/// How many keep the account alive, and can be relied on.
	pub providers: u32,
	/// How many keep the account alive for their own purpose only.
	pub sufficients: u32,
}

impl UnnamedCounts {
	/// Whether there is any reference.
	pub fn any(&self) -> bool {
		*self != Self::default()
	}

	/// The same references, for reasons that nobody knows.
	pub(crate) fn into_references<Reason>(self) -> References<Reason>
	where
		Reason: AccountReference + From<ReferenceReason>,
	{
		let mut references = References::default();
		references.set_count(ReferenceReason::UnnamedConsumer.into(), self.consumers);
		references.set_count(ReferenceReason::UnnamedProvider.into(), self.providers);
		references.set_count(ReferenceReason::UnnamedSufficient.into(), self.sufficients);
		references
	}
}

impl ReferenceReason {
	/// The unnamed reason that stands for references of the given kind.
	fn unnamed(kind: ReferenceKind) -> Self {
		match kind {
			ReferenceKind::Provider | ReferenceKind::SystemProvider { .. } => Self::UnnamedProvider,
			ReferenceKind::Sufficient => Self::UnnamedSufficient,
			ReferenceKind::BlockingConsumer | ReferenceKind::EvictableConsumer => {
				Self::UnnamedConsumer
			},
		}
	}
}

/// The references of an account while they get their names.
///
/// Never removes a reference without replacing it, except for [`Naming::forget_consumer`].
#[derive(DefaultNoBound)]
pub struct Naming<T: Config> {
	references: References<ReasonOf<T>>,
}

impl<T: Config> Naming<T> {
	fn take_unnamed(&mut self, kind: ReferenceKind) -> bool {
		let unnamed = ReferenceReason::unnamed(kind).into();
		match self.references.count(unnamed).checked_sub(1) {
			Some(count) => {
				self.references.set_count(unnamed, count);
				true
			},
			None => false,
		}
	}

	fn can_name(&self, reason: ReasonOf<T>) -> bool {
		reason.kind().is_counted() || self.references.count(reason) == 0
	}

	/// Whether a reference for `reason` already has its name.
	pub fn is_named(&self, reason: impl Into<ReasonOf<T>>) -> bool {
		self.references.count(reason.into()) > 0
	}

	/// The pallet has placed a reference for `reason`.
	///
	/// This is added if it is missing, so the pallet has to be sure.
	///
	/// If the reason is not counted, then this does nothing if it is already named. Otherwise, the
	/// pallet must do this only once for each reference.
	pub fn name(&mut self, reason: impl Into<ReasonOf<T>>) {
		let reason = reason.into();
		if self.can_name(reason) {
			self.take_unnamed(reason.kind());
			self.references
				.set_count(reason, self.references.count(reason).saturating_add(1));
		}
	}

	/// Like [`Self::name`], for a pallet that can only have a single reference for `reason`, even
	/// though its kind is counted.
	pub fn name_once(&mut self, reason: impl Into<ReasonOf<T>>) {
		let reason = reason.into();
		if self.references.count(reason) == 0 {
			self.name(reason);
		}
	}

	/// The pallet has placed a reference for `reason`, but it was not counted at that time.
	pub fn name_uncounted(&mut self, reason: impl Into<ReasonOf<T>>) {
		let reason = reason.into();
		if self.can_name(reason) {
			self.references
				.set_count(reason, self.references.count(reason).saturating_add(1));
		}
	}

	/// The pallet used to place a consumer reference that it does not need anymore.
	pub fn forget_consumer(&mut self) {
		self.take_unnamed(ReferenceKind::BlockingConsumer);
	}
}

/// A pallet that has placed references on accounts before they had names.
///
/// # Order of changes
///
/// An old account can get its names at any time, and the pallet then looks for its references in
/// its own storage. So if the pallet changes both, **it must change the reference first, and its
/// own storage second**. Otherwise, it cannot recognize a reference that it is about to remove, and
/// the reference stays without a name.
pub trait NameReferences<T: Config> {
	/// What the pallet needs to know in order to find references that it cannot find by the account
	/// alone. The default must be the hint that nothing is known.
	type Hints: Encode
		+ Decode
		+ DecodeWithMemTracking
		+ MaxEncodedLen
		+ TypeInfo
		+ Clone
		+ Eq
		+ Debug
		+ Default
		+ Send
		+ Sync
		+ 'static;

	/// Report all references that this pallet has placed on the account `who`.
	///
	/// This is also called for accounts that already have names. It must not change storage if
	/// `hints` is the default, since it is called whenever an old account is read.
	fn name_references(who: &T::AccountId, hints: &Self::Hints, naming: &mut Naming<T>);
}

impl<T: Config> NameReferences<T> for () {
	type Hints = ();
	fn name_references(_: &T::AccountId, _: &Self::Hints, _: &mut Naming<T>) {}
}

impl<T: Config, A: NameReferences<T>> NameReferences<T> for (A,) {
	type Hints = (A::Hints,);
	fn name_references(who: &T::AccountId, hints: &Self::Hints, naming: &mut Naming<T>) {
		A::name_references(who, &hints.0, naming)
	}
}

#[impl_trait_for_tuples::impl_for_tuples(2, 12)]
#[tuple_types_custom_trait_bound(NameReferences<T>)]
impl<T: Config> NameReferences<T> for Tuple {
	for_tuples!( type Hints = ( #( Tuple::Hints ),* ); );

	fn name_references(who: &T::AccountId, hints: &Self::Hints, naming: &mut Naming<T>) {
		for_tuples!( #( Tuple::name_references(who, &hints.Tuple, naming); )* );
	}
}

/// The hints of all pallets in [`Config::ReferenceNaming`].
pub type HintsOf<T> = <<T as Config>::ReferenceNaming as NameReferences<T>>::Hints;

impl<T: Config> Pallet<T> {
	pub(crate) fn is_unnamed(reason: ReasonOf<T>) -> bool {
		reason == ReferenceReason::UnnamedConsumer.into() ||
			reason == ReferenceReason::UnnamedProvider.into() ||
			reason == ReferenceReason::UnnamedSufficient.into()
	}

	/// Give names to those of the `references` of `who` that do not have one. **This is the only
	/// place where this is decided.**
	pub(crate) fn name_references(
		who: &T::AccountId,
		references: References<ReasonOf<T>>,
		hints: &HintsOf<T>,
	) -> References<ReasonOf<T>> {
		let existed = !references.is_empty();
		let mut naming = Naming { references };
		T::ReferenceNaming::name_references(who, hints, &mut naming);
		if existed && naming.references.is_empty() {
			defensive!("naming the references of an account must not delete it");
			naming.references.set_count(ReferenceReason::UnnamedProvider.into(), 1);
		}
		naming.references
	}

	/// See [`Pallet::poke_account`]. Returns whether anything changed.
	pub(crate) fn do_poke_account(who: &T::AccountId, hints: &HintsOf<T>) -> bool {
		if !Self::is_referenced(who) {
			return false;
		}
		let named =
			StoredReferences::Named(Self::name_references(who, Self::references(who), hints));
		Account::<T>::mutate(who, |account| {
			let changed = account.references != named;
			account.references = named;
			changed
		})
	}

	/// Give a name to one unnamed reference of `who`, or add it if there is none.
	///
	/// Does nothing if the account does not exist, or if the reason is not counted and already
	/// there. Only for a pallet that knows from its own storage that it has placed a reference on
	/// `who` which does not have a name yet.
	pub fn name_reference(who: &T::AccountId, reason: impl Into<ReasonOf<T>>) {
		if !Self::is_referenced(who) {
			return;
		}
		let mut naming = Naming::<T> { references: Self::references(who) };
		naming.name(reason);
		let named = StoredReferences::Named(naming.references);
		Account::<T>::mutate(who, |account| account.references = named);
	}

	/// Whether the account `who` exists.
	///
	/// The same as looking at [`Self::references`], but does not need to know their names.
	pub fn is_referenced(who: &T::AccountId) -> bool {
		Account::<T>::get(who).references.any()
	}

	/// Remove up to `count` references of `who` for reasons that nobody knows, and that are of the
	/// given kind. Returns how many were removed.
	///
	/// Only for migrations that clean up a reference which their own pallet has placed in the past.
	pub fn remove_unnamed(who: &T::AccountId, kind: ReferenceKind, count: u32) -> u32 {
		let unnamed = ReferenceReason::unnamed(kind).into();
		let mut removed = 0;
		let result = Self::update_references(who, |references| {
			let present = references.count(unnamed);
			removed = present.min(count);
			references.set_count(unnamed, present - removed);
			Ok(())
		});
		if result.is_ok() {
			removed
		} else {
			0
		}
	}
}

/// References without a name, as old accounts have them. Not available in the runtime, so that no
/// pallet can use them.
#[cfg(any(feature = "std", feature = "runtime-benchmarks"))]
impl<T: Config> Pallet<T> {
	fn change_test_reference(
		who: &T::AccountId,
		reason: ReferenceReason,
		change: impl FnOnce(u32) -> Option<u32>,
	) -> Result<crate::AccountStatus, sp_runtime::DispatchError> {
		Self::update_references(who, |references| {
			let count = change(references.count(reason.into()))
				.ok_or(sp_runtime::DispatchError::Other("no such test reference"))?;
			references.set_count(reason.into(), count);
			Ok(())
		})
	}

	/// Let the account `who` exist for no particular reason.
	pub fn add_test_provider(who: &T::AccountId) -> crate::AccountStatus {
		Self::change_test_reference(who, ReferenceReason::UnnamedProvider, |c| c.checked_add(1))
			.expect("a provider can always be added")
	}

	/// Undo [`Self::add_test_provider`].
	pub fn remove_test_provider(
		who: &T::AccountId,
	) -> Result<crate::AccountStatus, sp_runtime::DispatchError> {
		Self::change_test_reference(who, ReferenceReason::UnnamedProvider, |c| c.checked_sub(1))
	}

	/// Let something rely on the account `who`.
	pub fn add_test_consumer(
		who: &T::AccountId,
	) -> Result<crate::AccountStatus, sp_runtime::DispatchError> {
		Self::change_test_reference(who, ReferenceReason::UnnamedConsumer, |c| c.checked_add(1))
	}

	/// Undo [`Self::add_test_consumer`].
	pub fn remove_test_consumer(
		who: &T::AccountId,
	) -> Result<crate::AccountStatus, sp_runtime::DispatchError> {
		Self::change_test_reference(who, ReferenceReason::UnnamedConsumer, |c| c.checked_sub(1))
	}

	/// Let the account `who` exist for a reason that nothing can rely on.
	pub fn add_test_sufficient(who: &T::AccountId) -> crate::AccountStatus {
		Self::change_test_reference(who, ReferenceReason::UnnamedSufficient, |c| c.checked_add(1))
			.expect("a sufficient can always be added")
	}

	/// Undo [`Self::add_test_sufficient`].
	pub fn remove_test_sufficient(
		who: &T::AccountId,
	) -> Result<crate::AccountStatus, sp_runtime::DispatchError> {
		Self::change_test_reference(who, ReferenceReason::UnnamedSufficient, |c| c.checked_sub(1))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		mock::{
			new_test_ext, AssetNames, HasBalance, HasKeys, RuntimeOrigin, System, Test, TestReason,
			TestReason::*,
		},
		AccountInfo,
	};
	use frame_support::{assert_ok, dispatch::Pays, storage::unhashed, traits::StoredMap};

	const ALICE: u64 = 1;
	const BOB: u64 = 2;
	const CONSUMER: TestReason = TestReason::System(ReferenceReason::UnnamedConsumer);
	const PROVIDER: TestReason = TestReason::System(ReferenceReason::UnnamedProvider);

	/// Store Alice with nonce 7 and data 42, the way it was done before references had names.
	fn store_old(consumers: u32, providers: u32, sufficients: u32) {
		unhashed::put(
			&Account::<Test>::hashed_key_for(ALICE),
			&(7u64, consumers, providers, sufficients, 42u32),
		);
	}

	fn names() -> Vec<(TestReason, u32)> {
		System::references(&ALICE).iter().collect()
	}

	fn poke(assets: &[u32]) -> Pays {
		let hints = ((), assets.to_vec().try_into().unwrap());
		System::poke_account(RuntimeOrigin::signed(BOB), ALICE, hints.into())
			.unwrap()
			.pays_fee
	}

	use alloc::vec::Vec;

	#[test]
	fn old_account_decodes_and_encodes_the_same() {
		new_test_ext().execute_with(|| {
			store_old(3, 2, 1);
			let raw = unhashed::get_raw(&Account::<Test>::hashed_key_for(ALICE)).unwrap();
			let account = Account::<Test>::get(ALICE);
			let counts = UnnamedCounts { consumers: 3, providers: 2, sufficients: 1 };
			assert_eq!((*account.nonce, account.data), (7, 42));
			assert_eq!(account.references, StoredReferences::Unnamed(counts));
			assert_eq!(account.encode(), raw);

			// Changing something else does not lose what the numbers mean.
			System::inc_account_nonce(ALICE);
			assert!(matches!(Account::<Test>::get(ALICE).references, StoredReferences::Unnamed(_)));
		});
	}

	#[test]
	fn references_are_named_when_read_and_stored_when_changed() {
		new_test_ext().execute_with(|| {
			store_old(1, 1, 0);
			HasBalance::set(true);
			HasKeys::set(true);

			assert_eq!(names(), [(Balance, 1), (Keys, 1)]);
			assert!(matches!(Account::<Test>::get(ALICE).references, StoredReferences::Unnamed(_)));

			assert_ok!(System::add_reference(&ALICE, Delegation));
			let account = Account::<Test>::get(ALICE);
			assert!(matches!(account.references, StoredReferences::Named(_)));
			assert_eq!((*account.nonce, account.data), (7, 42));
			assert_eq!(names(), [(Balance, 1), (Delegation, 1), (Keys, 1)]);
		});
	}

	#[test]
	fn unknown_references_stay() {
		new_test_ext().execute_with(|| {
			store_old(3, 2, 0);
			HasBalance::set(true);
			HasKeys::set(true);
			assert_eq!(names(), [(CONSUMER, 2), (PROVIDER, 1), (Balance, 1), (Keys, 1)]);

			// They keep the account, even if everything that has a name is gone.
			HasBalance::set(false);
			HasKeys::set(false);
			assert_eq!(poke(&[]), Pays::No);
			assert_eq!(names(), [(CONSUMER, 3), (PROVIDER, 2)]);
			assert_ok!(System::set_references(&ALICE, [(Balance, false), (Keys, false)]));
			assert!(System::is_referenced(&ALICE));
		});
	}

	#[test]
	fn missing_reference_is_added() {
		new_test_ext().execute_with(|| {
			store_old(0, 1, 0);
			HasBalance::set(true);
			HasKeys::set(true);
			assert_eq!(names(), [(Balance, 1), (Keys, 1)]);
		});
	}

	#[test]
	fn poke_with_hints_works() {
		new_test_ext().execute_with(|| {
			store_old(3, 1, 0);
			HasBalance::set(true);
			AssetNames::set(vec![false, false, false]);

			// Without hints, assets cannot be found.
			assert_eq!(poke(&[]), Pays::No);
			assert_eq!(names(), [(CONSUMER, 3), (Balance, 1)]);
			// With some of them. Repeating or making up a hint makes no difference.
			assert_eq!(poke(&[1, 1, 99]), Pays::No);
			assert_eq!(names(), [(CONSUMER, 2), (Balance, 1), (Asset, 1)]);
			assert_eq!(poke(&[1]), Pays::Yes);
			// With the rest.
			assert_eq!(poke(&[0, 1, 2]), Pays::No);
			assert_eq!(names(), [(Balance, 1), (Asset, 3)]);
			assert_eq!(poke(&[0, 1, 2]), Pays::Yes);

			let account = Account::<Test>::get(ALICE);
			assert_eq!((*account.nonce, account.data), (7, 42));
		});
	}

	/// A pallet changes its reference to an account that was not converted yet, and the pallet is
	/// listed in `ReferenceNaming`. It makes no difference that the account is old.
	#[test]
	fn listed_pallet_can_change_references_of_an_old_account() {
		new_test_ext().execute_with(|| {
			HasBalance::set(true);

			// It adds its first reference. One consumer belongs to something else.
			store_old(1, 1, 0);
			HasKeys::set(false);
			assert_ok!(System::add_reference(&ALICE, Keys));
			assert_eq!(names(), [(CONSUMER, 1), (Balance, 1), (Keys, 1)]);

			// It adds a reference that it has placed before.
			store_old(2, 1, 0);
			HasKeys::set(true);
			assert_ok!(System::add_reference(&ALICE, Keys));
			assert_eq!(names(), [(CONSUMER, 1), (Balance, 1), (Keys, 1)]);

			// It removes a reference that it has placed before.
			store_old(2, 1, 0);
			assert_ok!(System::remove_reference(&ALICE, Keys));
			HasKeys::set(false);
			assert_eq!(names(), [(CONSUMER, 1), (Balance, 1)]);
		});
	}

	/// The same with a pallet that is not listed. The account can end up with a reference too many,
	/// but never with one too few.
	#[test]
	fn unlisted_pallet_leaves_unnamed_references_on_an_old_account() {
		new_test_ext().execute_with(|| {
			HasBalance::set(true);
			HasKeys::set(false);

			// It adds its first reference. This is right.
			store_old(1, 1, 0);
			assert_ok!(System::add_reference(&ALICE, Keys));
			assert_eq!(names(), [(CONSUMER, 1), (Balance, 1), (Keys, 1)]);

			// It adds a reference that it has placed before. Now there is one too many.
			store_old(1, 1, 0);
			assert_ok!(System::add_reference(&ALICE, Keys));
			assert_eq!(names(), [(CONSUMER, 1), (Balance, 1), (Keys, 1)]);

			// It removes a reference that it has placed before. The unnamed one stays.
			store_old(1, 1, 0);
			assert_ok!(System::remove_reference(&ALICE, Keys));
			assert_eq!(names(), [(CONSUMER, 1), (Balance, 1)]);

			// If the pallet gets listed before it removes the reference, then nothing is wrong.
			HasKeys::set(true);
			assert_eq!(poke(&[]), Pays::No);
			assert_eq!(names(), [(Balance, 1), (Keys, 1)]);
		});
	}

	#[test]
	fn naming_does_not_create_an_account() {
		new_test_ext().execute_with(|| {
			HasBalance::set(true);
			assert_eq!(poke(&[0]), Pays::Yes);
			System::name_reference(&ALICE, Keys);
			assert!(!Account::<Test>::contains_key(ALICE));
		});
	}

	#[test]
	fn remove_unnamed_works() {
		new_test_ext().execute_with(|| {
			store_old(2, 1, 0);
			HasKeys::set(true);
			// Only what is really unknown, and the last provider only if nothing needs it.
			assert_eq!(System::remove_unnamed(&ALICE, ReferenceKind::Provider, 1), 0);
			assert_eq!(System::remove_unnamed(&ALICE, ReferenceKind::BlockingConsumer, 5), 1);
			assert_eq!(names(), [(PROVIDER, 1), (Keys, 1)]);
		});
	}

	#[test]
	fn try_state_finds_wrong_references() {
		new_test_ext().execute_with(|| {
			let error = |message| Err(sp_runtime::DispatchError::Other(message));
			let keys = || System::ensure_references(Keys, |_| 1);
			store_old(1, 1, 0);
			HasKeys::set(true);
			assert_ok!(System::do_try_state());
			assert_ok!(keys());

			// The account is named, and then `Keys` is lost.
			assert_eq!(poke(&[]), Pays::No);
			assert_ok!(System::remove_reference(&ALICE, Keys));
			assert_eq!(System::do_try_state(), error("reference of a pallet is missing"));
			assert_eq!(keys(), error("wrong number of references"));

			// It has `Keys`, but nothing that provides for it.
			HasKeys::set(false);
			store_old(1, 0, 0);
			assert_eq!(
				System::do_try_state(),
				error("something relies on an account without a provider")
			);

			store_old(0, 0, 0);
			assert_eq!(System::do_try_state(), error("account without a reference"));
		});
	}

	#[test]
	fn view_function_shows_names_for_old_accounts() {
		new_test_ext().execute_with(|| {
			store_old(1, 1, 0);
			HasBalance::set(true);
			let details = System::account_details(ALICE);
			assert_eq!((*details.nonce, details.data), (7, 42));
			assert_eq!(details.references, [(CONSUMER, 1), (Balance, 1)]);
			assert_eq!(System::get(&ALICE), 42);
			let _: AccountInfo<u64, u32> = Decode::decode(
				&mut &unhashed::get_raw(&Account::<Test>::hashed_key_for(ALICE)).unwrap()[..],
			)
			.unwrap();
		});
	}
}
