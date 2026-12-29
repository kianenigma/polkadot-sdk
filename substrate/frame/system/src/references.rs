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

//! The references which decide whether an account exists.
//!
//! An account is a list of named reasons why it exists, or why it must keep existing. The names are
//! declared by pallets, see [`AccountReference`], and what a name means for the account is its
//! [`ReferenceKind`]. The list is stored in the account itself, see [`AccountInfo`].
//!
//! # Rules
//!
//! 1. An account exists if and only if it has a reference. It is created together with the first
//!    one, and deleted together with the last one, and in no other circumstance.
//! 2. The last provider cannot be removed while anything relies on the account.
//! 3. A reference that relies on the account can only be added if there is a provider.
//!
//! `update_references` is the only function that creates or deletes an account, and
//! `ensure_transition` is the only one that knows rules 2 and 3.
//!
//! Accounts which were stored before references had names are handled in [`crate::naming`]. Nothing
//! in here knows about them, except that `Pallet::named_account` converts them when they are read.

use crate::{naming::UnnamedCounts, Account, Config, Pallet};
use alloc::vec::Vec;
use codec::{
	Compact, CompactLen, Decode, Encode, EncodeLike, Error as CodecError, Input, MaxEncodedLen,
	Output,
};
use core::marker::PhantomData;
use frame_support::{
	defensive,
	traits::{AccountReference, Get, ReferenceKind, VariantCount},
	CloneNoBound, DebugNoBound, DefaultNoBound, EqNoBound, PartialEqNoBound,
};
use scale_info::TypeInfo;
use sp_runtime::{DispatchError, DispatchResult};
#[cfg(any(feature = "std", feature = "try-runtime"))]
use {frame_support::ensure, sp_runtime::TryRuntimeError};

/// The encoding of a [`Config::RuntimeReferenceReason`]: the index of the pallet, and the index of
/// its reason.
///
/// Accounts store this instead of the reason itself. If they stored a reason and its pallet was
/// removed from the runtime, then the whole account could not be decoded anymore. This way, the
/// reference stays in place and relies on the account, until something is done about it.
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Debug, Encode, Decode)]
struct ReferenceId([u8; 2]);

impl ReferenceId {
	fn new<Reason: AccountReference>(reason: &Reason) -> Self {
		let mut id = [0u8; 2];
		reason.using_encoded(|encoded| {
			debug_assert!(encoded.len() <= id.len(), "a reason is an enum of field-less enums");
			id.iter_mut().zip(encoded).for_each(|(id, encoded)| *id = *encoded);
		});
		Self(id)
	}

	fn reason<Reason: AccountReference>(&self) -> Option<Reason> {
		Reason::decode(&mut &self.0[..]).ok()
	}

	/// An unknown reason must not let the account be deleted.
	fn kind<Reason: AccountReference>(&self) -> ReferenceKind {
		self.reason::<Reason>()
			.map_or(ReferenceKind::BlockingConsumer, |reason| reason.kind())
	}
}

/// The named references of an account, and how many there are for each name.
///
/// Encodes like a `Vec<(Reason, Compact<u32>)>`, sorted by reason.
#[derive(CloneNoBound, DebugNoBound, DefaultNoBound, EqNoBound, PartialEqNoBound)]
pub struct References<Reason>(Vec<(ReferenceId, u32)>, PhantomData<Reason>);

impl<Reason> References<Reason> {
	/// Whether there is no reference at all.
	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}
}

impl<Reason: AccountReference> References<Reason> {
	/// The number of references for `reason`.
	pub fn count(&self, reason: Reason) -> u32 {
		let id = ReferenceId::new(&reason);
		self.0.iter().find(|(i, _)| *i == id).map_or(0, |(_, count)| *count)
	}

	/// Set the number of references for `reason`.
	///
	/// This does not check any rule. It is not public, so that only `update_references` and the
	/// code for naming the references of old accounts can use it.
	pub(crate) fn set_count(&mut self, reason: Reason, count: u32) {
		let id = ReferenceId::new(&reason);
		match (self.0.binary_search_by_key(&id, |(i, _)| *i), count) {
			(Ok(index), 0) => {
				self.0.remove(index);
			},
			(Ok(index), count) => self.0[index].1 = count,
			(Err(_), 0) => {},
			(Err(index), count) => self.0.insert(index, (id, count)),
		}
	}

	/// All reasons with the number of references for each.
	///
	/// Does not include what was placed by a pallet that is not in the runtime anymore.
	pub fn iter(&self) -> impl Iterator<Item = (Reason, u32)> + '_ {
		self.0.iter().filter_map(|(id, count)| Some((id.reason()?, *count)))
	}

	/// The number of references whose kind matches `predicate`.
	pub fn count_kind(&self, predicate: impl Fn(ReferenceKind) -> bool) -> u32 {
		self.0
			.iter()
			.filter(|(id, _)| predicate(id.kind::<Reason>()))
			.fold(0u32, |total, (_, count)| total.saturating_add(*count))
	}

	/// Whether anything can rely on the account.
	pub fn has_provider(&self) -> bool {
		self.0.iter().any(|(id, _)| id.kind::<Reason>().is_provider())
	}

	/// Whether anything relies on the account.
	pub fn is_relied_on(&self) -> bool {
		self.0.iter().any(|(id, _)| id.kind::<Reason>().relies_on_account())
	}
}

impl<Reason> Encode for References<Reason> {
	fn size_hint(&self) -> usize {
		1 + self.0.len() * 3
	}

	fn encode_to<O: Output + ?Sized>(&self, dest: &mut O) {
		Compact(self.0.len() as u32).encode_to(dest);
		for (id, count) in &self.0 {
			id.encode_to(dest);
			Compact(*count).encode_to(dest);
		}
	}
}
impl<Reason> EncodeLike for References<Reason> {}

impl<Reason> Decode for References<Reason> {
	fn decode<I: Input>(input: &mut I) -> Result<Self, CodecError> {
		let references = Vec::<(ReferenceId, Compact<u32>)>::decode(input)?;
		Ok(Self(references.into_iter().map(|(id, c)| (id, c.0)).collect(), PhantomData))
	}
}

impl<Reason: VariantCount> MaxEncodedLen for References<Reason> {
	fn max_encoded_len() -> usize {
		let reasons = Reason::VARIANT_COUNT;
		Compact::<u32>::compact_len(&reasons) +
			reasons as usize * (2 + Compact::<u32>::max_encoded_len())
	}
}

/// How the references of an account are stored.
#[derive(CloneNoBound, DebugNoBound, EqNoBound, PartialEqNoBound)]
pub enum StoredReferences<Reason> {
	/// With names.
	Named(References<Reason>),
	/// The account was not changed since references have names. See [`crate::naming`].
	Unnamed(UnnamedCounts),
}

impl<Reason> StoredReferences<Reason> {
	/// Whether there is any reference, which means that the account exists.
	pub fn any(&self) -> bool {
		match self {
			Self::Named(references) => !references.is_empty(),
			Self::Unnamed(counts) => counts.any(),
		}
	}
}

impl<Reason> Default for StoredReferences<Reason> {
	fn default() -> Self {
		Self::Named(References(Vec::new(), PhantomData))
	}
}

/// Information of an account.
///
/// # Encoding
///
/// `nonce`, [`NamedFormat`], `data` and the [`References`]. An account that was stored before
/// references had names has the [`UnnamedCounts`] instead of [`NamedFormat`], and nothing after the
/// `data`. Both can be decoded at any time, and are encoded in the format that they were decoded
/// from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountInfo<Nonce, AccountData, Reason = ()> {
	/// The number of transactions this account has sent.
	pub nonce: Nonce,
	/// The reasons why this account exists, and why it must keep existing.
	pub references: StoredReferences<Reason>,
	/// The additional data that belongs to this account. Used to store the balance(s) in a lot of
	/// chains.
	pub data: AccountData,
}

impl<Nonce, AccountData, Reason> Default for AccountInfo<Nonce, AccountData, Reason>
where
	Nonce: Default,
	AccountData: Default,
{
	fn default() -> Self {
		Self { nonce: Default::default(), references: Default::default(), data: Default::default() }
	}
}

/// Tells an account with named references apart from one without.
///
/// Is in the place of the three numbers that old accounts have, and as large as them. So `nonce`
/// and `data` are at the same position in both formats, and a tool that has the old one built in
/// still reads the right balance. The first number, for consumers, can never have been this high.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct NamedFormat;

impl NamedFormat {
	const MARKER: u32 = u32::MAX;
	const UNUSED: [u8; 8] = [0; 8];
}

/// Shows up as an enum with a single variant. The number of consumers in an old account is not a
/// valid variant, so a tool that only knows the new format fails to decode an old account, instead
/// of reading a wrong balance.
impl TypeInfo for NamedFormat {
	type Identity = Self;

	fn type_info() -> scale_info::Type {
		scale_info::Type::builder()
			.path(scale_info::Path::new("NamedFormat", module_path!()))
			.variant(scale_info::build::Variants::new().variant("Named", |variant| {
				variant.index(u8::MAX).fields(
					scale_info::build::Fields::unnamed().field(|field| field.ty::<[u8; 11]>()),
				)
			}))
	}
}

impl<Nonce, AccountData, Reason> Encode for AccountInfo<Nonce, AccountData, Reason>
where
	Nonce: Encode,
	AccountData: Encode,
{
	fn encode_to<O: Output + ?Sized>(&self, dest: &mut O) {
		self.nonce.encode_to(dest);
		match &self.references {
			StoredReferences::Named(references) => {
				(NamedFormat::MARKER, NamedFormat::UNUSED).encode_to(dest);
				self.data.encode_to(dest);
				references.encode_to(dest);
			},
			StoredReferences::Unnamed(counts) => {
				counts.encode_to(dest);
				self.data.encode_to(dest);
			},
		}
	}
}
impl<Nonce, AccountData, Reason> EncodeLike for AccountInfo<Nonce, AccountData, Reason>
where
	Nonce: Encode,
	AccountData: Encode,
{
}

impl<Nonce, AccountData, Reason> Decode for AccountInfo<Nonce, AccountData, Reason>
where
	Nonce: Decode,
	AccountData: Decode,
{
	fn decode<I: Input>(input: &mut I) -> Result<Self, CodecError> {
		let nonce = Nonce::decode(input)?;
		match u32::decode(input)? {
			NamedFormat::MARKER => {
				<[u8; 8]>::decode(input)?;
				let data = AccountData::decode(input)?;
				let references = StoredReferences::Named(Decode::decode(input)?);
				Ok(Self { nonce, references, data })
			},
			consumers => {
				let (providers, sufficients) = Decode::decode(input)?;
				let counts = UnnamedCounts { consumers, providers, sufficients };
				let data = AccountData::decode(input)?;
				Ok(Self { nonce, references: StoredReferences::Unnamed(counts), data })
			},
		}
	}
}

impl<Nonce, AccountData, Reason> MaxEncodedLen for AccountInfo<Nonce, AccountData, Reason>
where
	Nonce: MaxEncodedLen,
	AccountData: MaxEncodedLen,
	Reason: VariantCount,
{
	fn max_encoded_len() -> usize {
		// `NamedFormat` is as large as `UnnamedCounts`.
		Nonce::max_encoded_len() +
			UnnamedCounts::max_encoded_len() +
			AccountData::max_encoded_len() +
			References::<Reason>::max_encoded_len()
	}
}

mod layout {
	use super::*;

	/// What [`super::AccountInfo`] looks like in the metadata.
	#[derive(TypeInfo)]
	#[allow(dead_code)]
	pub struct AccountInfo<Nonce, AccountData, Reason> {
		/// The number of transactions this account has sent.
		nonce: Nonce,
		format: NamedFormat,
		/// The additional data that belongs to this account.
		data: AccountData,
		/// The reasons why this account exists, and how often it is referenced for each.
		references: Vec<(Reason, Compact<u32>)>,
	}
}

impl<Nonce, AccountData, Reason> TypeInfo for AccountInfo<Nonce, AccountData, Reason>
where
	Nonce: TypeInfo + 'static,
	AccountData: TypeInfo + 'static,
	Reason: TypeInfo + 'static,
{
	type Identity = layout::AccountInfo<Nonce, AccountData, Reason>;

	fn type_info() -> scale_info::Type {
		Self::Identity::type_info()
	}
}

/// The account type of a runtime.
pub type AccountInfoOf<T> =
	AccountInfo<<T as Config>::Nonce, <T as Config>::AccountData, ReasonOf<T>>;

/// The reference reason of a runtime.
pub type ReasonOf<T> = <T as Config>::RuntimeReferenceReason;

/// The account as shown by the view function `account_details`.
#[derive(Clone, Debug, Eq, PartialEq, Encode, Decode, TypeInfo)]
pub struct AccountDetails<Nonce, AccountData, Reason> {
	/// The number of transactions this account has sent.
	pub nonce: Nonce,
	/// The additional data that belongs to this account, such as its balance.
	pub data: AccountData,
	/// The reasons why this account exists, and how often it is referenced for each.
	pub references: Vec<(Reason, u32)>,
}

/// What happened to the account when its references were changed.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum AccountStatus {
	/// The account was created.
	Created,
	/// The account existed before and still does.
	Exists,
	/// The account was deleted.
	Deleted,
	/// The account did not exist before, and still does not.
	Missing,
}

impl<T: Config> Pallet<T> {
	/// Change the references of the account `who`. **This is the only place where an account is
	/// created or deleted.**
	///
	/// - `change`: what to do with the references. It gets the current ones, which are empty if the
	///   account does not exist. If it returns an error, then nothing happens.
	///
	/// Returns an error if the outcome is not allowed, see [`Self::ensure_transition`]. Nothing is
	/// written in that case.
	///
	/// The hooks for new and killed accounts are called after everything is written, so they can
	/// access the account.
	pub(crate) fn update_references(
		who: &T::AccountId,
		change: impl FnOnce(&mut References<ReasonOf<T>>) -> DispatchResult,
	) -> Result<AccountStatus, DispatchError> {
		let (mut account, before) = Self::named_account(who);
		let mut after = before.clone();
		change(&mut after)?;
		Self::ensure_transition(&before, &after)?;

		let status = match (before.is_empty(), after.is_empty()) {
			(true, true) => return Ok(AccountStatus::Missing),
			(true, false) => AccountStatus::Created,
			(false, false) => AccountStatus::Exists,
			(false, true) => AccountStatus::Deleted,
		};

		let after = StoredReferences::Named(after);
		match status {
			AccountStatus::Deleted => Account::<T>::remove(who),
			// Also not equal if the account just got named references.
			_ if account.references != after => {
				account.references = after;
				Account::<T>::insert(who, account);
			},
			_ => {},
		}
		match status {
			AccountStatus::Created => Self::on_created_account(who.clone()),
			AccountStatus::Deleted => Self::on_killed_account(who.clone()),
			AccountStatus::Exists | AccountStatus::Missing => {},
		}
		Ok(status)
	}

	/// Whether the references of an account can change from `before` to `after`.
	fn ensure_transition(
		before: &References<ReasonOf<T>>,
		after: &References<ReasonOf<T>>,
	) -> DispatchResult {
		if after.has_provider() {
			return Ok(());
		}
		if before.has_provider() && after.is_relied_on() {
			return Err(DispatchError::ConsumerRemaining);
		}
		let relying = |references: &References<ReasonOf<T>>| {
			references.count_kind(|kind| kind.relies_on_account())
		};
		if relying(after) > relying(before) {
			return Err(DispatchError::NoProviders);
		}
		// Either nothing relies on the account, or an old account already had no provider. The
		// latter can still be changed, and keeps existing until nothing relies on it anymore.
		Ok(())
	}

	/// The account `who` with its references, which have names even if they are stored without.
	fn named_account(who: &T::AccountId) -> (AccountInfoOf<T>, References<ReasonOf<T>>) {
		let account = Account::<T>::get(who);
		let references = match &account.references {
			StoredReferences::Named(references) => references.clone(),
			StoredReferences::Unnamed(counts) => {
				Self::name_references(who, counts.clone().into_references(), &Default::default())
			},
		};
		(account, references)
	}

	/// Add a reference for `reason` to `reference`, if the rules about the reason itself allow it.
	fn increase(references: &mut References<ReasonOf<T>>, reason: ReasonOf<T>) -> DispatchResult {
		if Self::is_unnamed(reason) {
			// These only stand for what old accounts already have.
			defensive!("unnamed references cannot be added");
			return Err(DispatchError::Other("unnamed references cannot be added"));
		}
		let kind = reason.kind();
		if !kind.is_counted() {
			references.set_count(reason, 1);
			return Ok(());
		}
		if matches!(kind, ReferenceKind::EvictableConsumer) {
			let refuses = references.iter().any(|(reason, _)| {
				matches!(reason.kind(), ReferenceKind::SystemProvider { accept_evictable: false })
			});
			if refuses {
				return Err(DispatchError::Other("the account refuses evictable references"));
			}
			let total =
				references.count_kind(|kind| matches!(kind, ReferenceKind::EvictableConsumer));
			if total >= T::MaxEvictable::get() {
				return Err(DispatchError::TooManyConsumers);
			}
		}
		let count = references.count(reason).checked_add(1);
		references.set_count(reason, count.ok_or(DispatchError::TooManyConsumers)?);
		Ok(())
	}

	/// Reference the account `who` for `reason`.
	///
	/// If the [`ReferenceKind`] is not counted, then this does nothing if the reference is already
	/// there. If it is counted, then the caller has to know how often it did this, and call
	/// [`Self::remove_reference`] exactly as often.
	pub fn add_reference(
		who: &T::AccountId,
		reason: impl Into<ReasonOf<T>>,
	) -> Result<AccountStatus, DispatchError> {
		let reason = reason.into();
		Self::update_references(who, |references| Self::increase(references, reason))
	}

	/// Whether [`Self::add_reference`] would succeed.
	pub fn can_add_reference(who: &T::AccountId, reason: impl Into<ReasonOf<T>>) -> bool {
		let (_, before) = Self::named_account(who);
		let mut after = before.clone();
		Self::increase(&mut after, reason.into())
			.and_then(|()| Self::ensure_transition(&before, &after))
			.is_ok()
	}

	/// Remove one reference for `reason` from the account `who`.
	///
	/// Does nothing if there is none, which is unexpected for a reason that is counted. Can only
	/// fail if this is the last provider, and something relies on the account.
	pub fn remove_reference(
		who: &T::AccountId,
		reason: impl Into<ReasonOf<T>>,
	) -> Result<AccountStatus, DispatchError> {
		let reason = reason.into();
		Self::update_references(who, |references| {
			match references.count(reason).checked_sub(1) {
				Some(count) => references.set_count(reason, count),
				None if reason.kind().is_counted() => {
					log::error!(target: crate::LOG_TARGET, "no reference to remove for {reason:?}");
				},
				None => {},
			}
			Ok(())
		})
	}

	/// Add or remove several references of `who` at once, so that the rules only apply to the
	/// outcome.
	///
	/// - `changes`: which reference should be there. Must not be used for reasons that are counted.
	pub fn set_references<Reason: Into<ReasonOf<T>>, const N: usize>(
		who: &T::AccountId,
		changes: [(Reason, bool); N],
	) -> Result<AccountStatus, DispatchError> {
		Self::update_references(who, |references| {
			for (reason, present) in changes {
				let reason = reason.into();
				match present {
					true => Self::increase(references, reason)?,
					false => references.set_count(reason, 0),
				}
			}
			Ok(())
		})
	}

	/// The references to the account `who`.
	pub fn references(who: &T::AccountId) -> References<ReasonOf<T>> {
		Self::named_account(who).1
	}

	/// Whether the account `who` is referenced for `reason`.
	pub fn has_reference(who: &T::AccountId, reason: impl Into<ReasonOf<T>>) -> bool {
		Self::references(who).count(reason.into()) > 0
	}

	/// Whether the account `who` belongs to a pallet. See [`ReferenceKind::SystemProvider`].
	pub fn has_system_provider(who: &T::AccountId) -> bool {
		Self::references(who)
			.iter()
			.any(|(reason, _)| matches!(reason.kind(), ReferenceKind::SystemProvider { .. }))
	}

	/// Whether the account `who` has to keep the provider `reason`, since something relies on the
	/// account, and there is no other provider.
	pub fn is_provider_required(who: &T::AccountId, reason: impl Into<ReasonOf<T>>) -> bool {
		let references = Self::references(who);
		references.is_relied_on() && Self::is_sole(&references, reason.into())
	}

	/// Whether `reason` is the only provider of the account `who`.
	pub fn is_sole_provider(who: &T::AccountId, reason: impl Into<ReasonOf<T>>) -> bool {
		Self::is_sole(&Self::references(who), reason.into())
	}

	fn is_sole(references: &References<ReasonOf<T>>, reason: ReasonOf<T>) -> bool {
		references.count(reason) == 1 && references.count_kind(|kind| kind.is_provider()) == 1
	}

	/// The number of references that keep `who` alive and that others can rely on.
	pub fn providers(who: &T::AccountId) -> u32 {
		Self::references(who).count_kind(|kind| kind.is_provider())
	}

	/// The number of references that keep `who` alive, but that others cannot rely on.
	pub fn sufficients(who: &T::AccountId) -> u32 {
		Self::references(who).count_kind(|kind| matches!(kind, ReferenceKind::Sufficient))
	}

	/// The number of references that rely on the account `who`.
	pub fn consumers(who: &T::AccountId) -> u32 {
		Self::references(who).count_kind(|kind| kind.relies_on_account())
	}
}

#[cfg(any(feature = "std", feature = "try-runtime"))]
impl<T: Config> Pallet<T> {
	/// Check every account:
	///
	/// - It follows the rules of [this module](self).
	/// - No reference is missing, according to the pallets in [`Config::ReferenceNaming`]. Those
	///   that need a hint are not checked.
	pub fn do_try_state() -> Result<(), TryRuntimeError> {
		Self::try_for_each_account(|who, references| {
			// Also the case if the account cannot be decoded.
			ensure!(!references.is_empty(), "account without a reference");
			ensure!(
				references.has_provider() || !references.is_relied_on(),
				"something relies on an account without a provider"
			);
			let named = Self::name_references(who, references.clone(), &Default::default());
			ensure!(named == *references, "reference of a pallet is missing");
			Ok(())
		})
	}

	/// Check that each account has exactly the `expected` number of references for `reason`.
	///
	/// For the `try_state` of the pallet that the reason belongs to.
	pub fn ensure_references(
		reason: impl Into<ReasonOf<T>>,
		expected: impl Fn(&T::AccountId) -> u32,
	) -> Result<(), TryRuntimeError> {
		let reason = reason.into();
		Self::try_for_each_account(|who, references| {
			ensure!(references.count(reason) == expected(who), "wrong number of references");
			Ok(())
		})
	}

	fn try_for_each_account(
		check: impl Fn(&T::AccountId, &References<ReasonOf<T>>) -> Result<(), TryRuntimeError>,
	) -> Result<(), TryRuntimeError> {
		Account::<T>::iter_keys().try_for_each(|who| {
			let references = Self::references(&who);
			check(&who, &references).inspect_err(|error| {
				log::error!(target: crate::LOG_TARGET, "{who:?} has {references:?}: {error:?}");
			})
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		mock::{new_test_ext, Killed, System, Test, TestReason, TestReason::*},
		ReferenceReason,
	};
	use frame_support::{assert_noop, assert_ok, hypothetically, traits::StoredMap};

	const ALICE: u64 = 1;

	fn exists() -> bool {
		Account::<Test>::contains_key(ALICE)
	}

	#[test]
	fn encoding_works() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Balance).unwrap();
			System::add_reference(&ALICE, Asset).unwrap();
			System::add_reference(&ALICE, Asset).unwrap();
			System::insert(&ALICE, 42).unwrap();
			System::inc_account_nonce(ALICE);
			let account = Account::<Test>::get(ALICE);

			// nonce, marker, unused bytes, data, references. A `TestReason` is one byte, and stored
			// as two.
			let expected = (
				account.nonce,
				u32::MAX,
				[0u8; 8],
				42u32,
				vec![([1u8, 0u8], Compact(1u32)), ([4u8, 0u8], Compact(2u32))],
			);
			assert_eq!(account.encode(), expected.encode());
			assert_eq!(AccountInfoOf::<Test>::decode(&mut &account.encode()[..]), Ok(account));
		});
	}

	#[test]
	fn nonce_and_data_are_where_they_were_in_old_accounts() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Balance).unwrap();
			System::insert(&ALICE, 42).unwrap();
			System::inc_account_nonce(ALICE);
			let nonce = System::account_nonce(ALICE);

			type OldLayout = (u64, u32, u32, u32, u32);
			let (old_nonce, _, _, _, old_data) =
				OldLayout::decode(&mut &Account::<Test>::get(ALICE).encode()[..]).unwrap();
			assert_eq!((old_nonce, old_data), (*nonce, 42));
		});
	}

	/// An ordinary account is only slightly larger than it was with three counters.
	#[test]
	fn encoded_size_is_reasonable() {
		type Info = AccountInfo<u32, [u128; 4], TestReason>;
		let old = StoredReferences::Unnamed(UnnamedCounts::default());
		let old = Info { nonce: 0, references: old, data: [0; 4] }.encoded_size();
		assert_eq!(old, 80);

		let mut references = References::default();
		let mut size = |reason| {
			references.set_count(reason, 1);
			let references = StoredReferences::Named(references.clone());
			Info { nonce: 0, references, data: [0; 4] }.encoded_size()
		};
		assert_eq!([size(Balance), size(Keys), size(Asset)], [84, 87, 90]);
	}

	/// If a pallet is removed from the runtime, then its references stay, and keep the account.
	#[test]
	fn unknown_reason_does_not_break_the_account() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Balance).unwrap();
			System::insert(&ALICE, 42).unwrap();
			let mut account = Account::<Test>::get(ALICE);
			let StoredReferences::Named(references) = &mut account.references else {
				unreachable!()
			};
			references.0.push((ReferenceId([200, 0]), 1));
			frame_support::storage::unhashed::put(
				&Account::<Test>::hashed_key_for(ALICE),
				&account,
			);

			assert_eq!(System::account(ALICE).data, 42);
			assert_eq!(System::references(&ALICE).iter().collect::<Vec<_>>(), [(Balance, 1)]);
			assert_eq!(System::consumers(&ALICE), 1);
			assert_noop!(
				System::remove_reference(&ALICE, Balance),
				DispatchError::ConsumerRemaining
			);
			assert_ok!(System::add_reference(&ALICE, Keys));
			assert_eq!(System::consumers(&ALICE), 2);
		});
	}

	#[test]
	fn one_reference_per_reason_unless_counted() {
		new_test_ext().execute_with(|| {
			assert_eq!(System::add_reference(&ALICE, Balance), Ok(AccountStatus::Created));
			for reason in [Balance, Keys, Pot] {
				for _ in 0..2 {
					assert_eq!(System::add_reference(&ALICE, reason), Ok(AccountStatus::Exists));
					assert_eq!(System::references(&ALICE).count(reason), 1);
				}
			}
			assert_ok!(System::remove_reference(&ALICE, Pot));
			for reason in [Asset, SufficientAsset] {
				for count in 1..4 {
					assert_eq!(System::add_reference(&ALICE, reason), Ok(AccountStatus::Exists));
					assert_eq!(System::references(&ALICE).count(reason), count);
				}
			}

			// Removing more often than adding does not affect any other reason.
			assert_ok!(System::add_reference(&ALICE, Delegation));
			for _ in 0..2 {
				assert_ok!(System::remove_reference(&ALICE, Balance));
			}
			assert!(System::has_reference(&ALICE, Delegation));
			assert_eq!(System::providers(&ALICE), 1);
		});
	}

	#[test]
	fn last_provider_cannot_leave_while_needed() {
		new_test_ext().execute_with(|| {
			assert_ok!(System::add_reference(&ALICE, Balance));
			assert_ok!(System::add_reference(&ALICE, SufficientAsset));
			for reason in [Keys, Asset] {
				hypothetically!({
					assert_ok!(System::add_reference(&ALICE, reason));
					assert!(System::is_provider_required(&ALICE, Balance));
					assert_noop!(
						System::remove_reference(&ALICE, Balance),
						DispatchError::ConsumerRemaining
					);

					// Another provider makes it possible.
					hypothetically!({
						assert_ok!(System::add_reference(&ALICE, Delegation));
						assert!(!System::is_provider_required(&ALICE, Balance));
						assert_ok!(System::remove_reference(&ALICE, Balance));
					});

					// And so does removing what relies on it.
					assert_ok!(System::remove_reference(&ALICE, reason));
					assert_ok!(System::remove_reference(&ALICE, Balance));
				});
			}
		});
	}

	#[test]
	fn what_can_be_added_to_which_account() {
		new_test_ext().execute_with(|| {
			let check = |reason, expected: DispatchResult| {
				hypothetically!({
					assert_eq!(System::can_add_reference(&ALICE, reason), expected.is_ok());
					assert_eq!(System::add_reference(&ALICE, reason).map(|_| ()), expected);
				});
			};
			// Nothing can rely on an account that does not exist.
			check(Keys, Err(DispatchError::NoProviders));
			check(Asset, Err(DispatchError::NoProviders));
			for reason in [Balance, SufficientAsset, Pot] {
				check(reason, Ok(()));
			}

			// A sufficient asset only pays for itself.
			assert_ok!(System::add_reference(&ALICE, SufficientAsset));
			check(Keys, Err(DispatchError::NoProviders));
			check(Asset, Err(DispatchError::NoProviders));

			assert_ok!(System::add_reference(&ALICE, Balance));
			check(Keys, Ok(()));
			check(Asset, Ok(()));
		});
	}

	#[test]
	fn account_is_deleted_with_the_last_reference_only() {
		new_test_ext().execute_with(|| {
			for reason in [Balance, SufficientAsset, Keys] {
				assert_ok!(System::add_reference(&ALICE, reason));
			}
			System::insert(&ALICE, 42).unwrap();

			// The sufficient asset never prevents its own removal, and `Keys` still needs
			// `Balance`.
			assert_eq!(
				System::remove_reference(&ALICE, SufficientAsset),
				Ok(AccountStatus::Exists)
			);
			assert_eq!(System::remove_reference(&ALICE, Keys), Ok(AccountStatus::Exists));
			assert_eq!(System::account(ALICE).data, 42);
			assert!(Killed::get().is_empty());

			assert_eq!(System::remove_reference(&ALICE, Balance), Ok(AccountStatus::Deleted));
			assert!(!exists());
			assert_eq!(Killed::get(), vec![ALICE]);
			assert_eq!(System::remove_reference(&ALICE, Balance), Ok(AccountStatus::Missing));
			assert_eq!(Killed::get(), vec![ALICE]);
		});
	}

	/// Old accounts can be in a state that is not possible otherwise. They are kept.
	#[test]
	fn account_that_is_relied_on_without_a_provider_is_kept() {
		new_test_ext().execute_with(|| {
			let mut references = References::default();
			references.set_count(Keys, 1);
			references.set_count(SufficientAsset, 1);
			Account::<Test>::mutate(ALICE, |account| {
				account.references = StoredReferences::Named(references)
			});

			assert_eq!(
				System::remove_reference(&ALICE, SufficientAsset),
				Ok(AccountStatus::Exists)
			);
			assert_noop!(System::add_reference(&ALICE, Asset), DispatchError::NoProviders);
			assert_ok!(System::add_reference(&ALICE, Balance));
			assert_eq!(System::remove_reference(&ALICE, Keys), Ok(AccountStatus::Exists));
			assert_eq!(System::remove_reference(&ALICE, Balance), Ok(AccountStatus::Deleted));
		});
	}

	#[test]
	fn set_references_only_checks_the_outcome() {
		new_test_ext().execute_with(|| {
			assert_eq!(
				System::set_references(&ALICE, [(Keys, true), (Balance, true)]),
				Ok(AccountStatus::Created)
			);
			assert_noop!(
				System::set_references(&ALICE, [(Balance, false)]),
				DispatchError::ConsumerRemaining
			);
			assert_eq!(
				System::set_references(&ALICE, [(Balance, false), (Keys, false)]),
				Ok(AccountStatus::Deleted)
			);
		});
	}

	#[test]
	fn evictable_references_are_limited() {
		new_test_ext().execute_with(|| {
			assert_ok!(System::add_reference(&ALICE, Balance));
			let max: u32 = <Test as Config>::MaxEvictable::get();
			for _ in 0..max {
				assert_ok!(System::add_reference(&ALICE, Asset));
			}
			assert_noop!(System::add_reference(&ALICE, Asset), DispatchError::TooManyConsumers);
			// Nothing else is.
			for reason in [Keys, SufficientAsset, Delegation] {
				assert_ok!(System::add_reference(&ALICE, reason));
			}
		});
	}

	#[test]
	fn system_owned_account_decides_about_evictable_references() {
		new_test_ext().execute_with(|| {
			assert_ok!(System::add_reference(&ALICE, OpenPot));
			assert!(System::has_system_provider(&ALICE));
			assert_ok!(System::add_reference(&ALICE, Asset));
			assert_ok!(System::remove_reference(&ALICE, Asset));

			assert_ok!(System::add_reference(&ALICE, Pot));
			assert!(!System::can_add_reference(&ALICE, Asset));
			assert!(System::add_reference(&ALICE, Asset).is_err());
			assert_ok!(System::add_reference(&ALICE, Keys));
		});
	}

	#[test]
	#[should_panic = "unnamed references cannot be added"]
	fn unnamed_references_cannot_be_added() {
		new_test_ext().execute_with(|| {
			let _ = System::add_reference(&ALICE, ReferenceReason::UnnamedProvider);
		});
	}
}
