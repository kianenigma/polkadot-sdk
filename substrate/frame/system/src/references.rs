// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not //! The references which decide whether an account exists.
//! An account exists for as long as anything references it, and this pallet is the only one that
//! deletes it. There are three groups of references, all stored in [`AccountReferences`]:
//!
//! - **Named**: a [`Config::RuntimeReferenceReason`] that is either there or not. Placing it twice
//!   is the same as placing it once. A pallet can only name its own reasons, so it cannot remove
//!   the reference of another pallet. See [`ReferenceKind`] for what a name can mean.
//! - **Counted**: *items*, of which an account can have many, such as the balance of an asset. An
//!   item either relies on the account ([`Pallet::add_item`]), or is a reason for the account to
//!   exist, but not one that others can rely on ([`Pallet::add_sufficient_item`]). The pallet which
//!   stores the item knows that it is counted.
//! - **Legacy**: what was counted by the functions which do not say who references the account. A
//!   pallet turns a legacy reference into its own by calling [`Pallet::name_legacy_reference`] or
//!   one of its siblings. What nobody claims stays, and keeps the account from being deleted.
//!
//! # Rules
//!
//! 1. The account is deleted when the last reference is gone, and not earlier.
//! 2. The last provider cannot leave while something relies on the account.
//! 3. Nothing new can rely on an account without a provider.
//! 4. An account that already breaks rule 2 can still be changed. It is kept, not deleted.

use crate::{
	Account, AccountInfo, Config, ConsumerLimits, DecRefStatus, IncRefStatus, Pallet, RefCount,
};
use alloc::vec::Vec;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use core::marker::PhantomData;
use frame_support::traits::{
	AccountReference, Get, OnAccountDataDropped, ReferenceKind, VariantCount,
};
use scale_info::TypeInfo;
use sp_runtime::{DispatchError, DispatchResult, Saturating};

const LOG_TARGET: &str = "runtime::system::references";

/// The number of named references that an account can store.
pub const MAX_NAMED_REFERENCES: u32 = u16::BITS;

/// All references to an account.
///
/// This has the layout of the three `u32` counters that it replaces: `consumers`, `providers` and
/// `sufficients`. Each is split in two, and the half that was always zero has a new meaning. An
/// account which was stored with counters therefore decodes into the same counts of legacy
/// references, and needs no migration.
#[derive(
	Clone,
	Copy,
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
pub struct AccountReferences {
	/// Unnamed references that rely on the account.
	pub legacy_consumers: u16,
	/// Items that rely on the account.
	pub items: u16,
	/// Unnamed references that keep the account alive and that others can rely on.
	pub legacy_providers: u16,
	/// One bit for each [`Config::RuntimeReferenceReason`]. See [`Config::ReferenceSlots`].
	pub named: u16,
	/// Unnamed references that keep the account alive, but that others cannot rely on.
	pub legacy_sufficients: u16,
	/// Items that keep the account alive, but that others cannot rely on.
	pub sufficient_items: u16,
}

impl AccountReferences {
	/// Only legacy references, with the given counts.
	pub fn legacy(consumers: RefCount, providers: RefCount, sufficients: RefCount) -> Self {
		let narrow = |count: RefCount| u16::try_from(count).unwrap_or(u16::MAX);
		Self {
			legacy_consumers: narrow(consumers),
			legacy_providers: narrow(providers),
			legacy_sufficients: narrow(sufficients),
			..Default::default()
		}
	}

	/// Whether there is any reference. If not, the account does not exist.
	pub fn any(&self) -> bool {
		*self != Self::default()
	}
}

impl<Nonce, AccountData> AccountInfo<Nonce, AccountData> {
	/// Create from the three counters which this type used to consist of.
	pub fn from_legacy_counts(
		nonce: Nonce,
		consumers: RefCount,
		providers: RefCount,
		sufficients: RefCount,
		data: AccountData,
	) -> Self {
		let references = AccountReferences::legacy(consumers, providers, sufficients);
		Self { nonce, references, data }
	}
}

/// Decides which bit of [`AccountReferences::named`] stands for which reason.
pub trait ReferenceSlots<Reason> {
	/// The bit of `reason`.
	fn slot(reason: &Reason) -> Option<u8>;

	/// The reason that is stored in the bit `slot`.
	fn reason(slot: u8) -> Option<Reason>;
}

/// Assigns slots by the order of the reasons.
impl<Reason: AccountReference> ReferenceSlots<Reason> for () {
	fn slot(reason: &Reason) -> Option<u8> {
		u8::try_from(reason.index()).ok()
	}

	fn reason(slot: u8) -> Option<Reason> {
		Reason::from_index(slot.into())
	}
}

/// Assigns slots explicitly, so that they stay the same when the runtime changes.
///
/// Never give the slot of a removed reason to another one, unless no account uses it anymore.
pub struct FixedReferenceSlots<Slots>(PhantomData<Slots>);
impl<Reason: AccountReference + 'static, Slots: Get<&'static [(u8, Reason)]>> ReferenceSlots<Reason>
	for FixedReferenceSlots<Slots>
{
	fn slot(reason: &Reason) -> Option<u8> {
		Slots::get().iter().find(|(_, r)| r == reason).map(|(slot, _)| *slot)
	}

	fn reason(slot: u8) -> Option<Reason> {
		Slots::get().iter().find(|(s, _)| *s == slot).map(|(_, reason)| *reason)
	}
}

/// Ensures that every reason has a slot of its own.
pub(crate) fn check_slots<T: Config>() {
	let mut used = 0u16;
	for index in 0..T::RuntimeReferenceReason::VARIANT_COUNT {
		let reason = T::RuntimeReferenceReason::from_index(index)
			.expect("index is less than the number of reasons");
		assert_eq!(reason.index(), index, "{reason:?} has an inconsistent index");
		let slot = T::ReferenceSlots::slot(&reason)
			.unwrap_or_else(|| panic!("{reason:?} has no slot in `ReferenceSlots`"));
		assert!(
			u32::from(slot) < MAX_NAMED_REFERENCES,
			"{reason:?} has slot {slot}, but there are only {MAX_NAMED_REFERENCES}"
		);
		assert_eq!(used & (1 << slot), 0, "slot {slot} is used more than once");
		assert!(T::ReferenceSlots::reason(slot) == Some(reason), "slot {slot} is ambiguous");
		used |= 1 << slot;
	}
}

/// Whether the rules about providers are checked.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Enforcement {
	/// Refuse changes that violate the rules.
	Enforce,
	/// Make the change in any case.
	///
	/// This can lead to an account that something relies on without a provider. It is kept until
	/// that is gone. Only for callers whose API has no way to return an error.
	Force,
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

/// Who takes care of the account data if the account is deleted.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum DataOwner {
	/// Pass it to [`Config::OnAccountDataDropped`].
	Handler,
	/// The caller does.
	Caller,
}

impl<T: Config> Pallet<T> {
	fn bit(reason: T::RuntimeReferenceReason) -> u16 {
		// Checked in `integrity_test` for all reasons.
		T::ReferenceSlots::slot(&reason)
			.and_then(|slot| 1u16.checked_shl(slot.into()))
			.unwrap_or_else(|| {
				frame_support::defensive!("reason without a slot");
				0
			})
	}

	/// All named references in `references`.
	pub fn named_references(references: &AccountReferences) -> Vec<T::RuntimeReferenceReason> {
		Self::iter_named(references).collect()
	}

	fn iter_named(
		references: &AccountReferences,
	) -> impl Iterator<Item = T::RuntimeReferenceReason> {
		let named = references.named;
		(0..u16::BITS as u8)
			.filter(move |slot| named & (1 << slot) != 0)
			.filter_map(T::ReferenceSlots::reason)
	}

	fn count_providers(references: &AccountReferences) -> RefCount {
		let named = Self::iter_named(references).filter(|r| r.kind().provides()).count();
		RefCount::from(references.legacy_providers).saturating_add(named as RefCount)
	}

	fn count_consumers(references: &AccountReferences) -> RefCount {
		let named = Self::iter_named(references).filter(|r| !r.kind().provides()).count();
		RefCount::from(references.legacy_consumers)
			.saturating_add(references.items.into())
			.saturating_add(named as RefCount)
	}

	/// The only place where an account is created or deleted.
	fn update_references(
		who: &T::AccountId,
		enforcement: Enforcement,
		data_owner: DataOwner,
		f: impl FnOnce(&mut AccountReferences) -> DispatchResult,
	) -> Result<AccountStatus, DispatchError> {
		let mut account = Account::<T>::get(who);
		let before = account.references;
		f(&mut account.references)?;
		let after = account.references;

		if after == before {
			return Ok(if before.any() { AccountStatus::Exists } else { AccountStatus::Missing });
		}

		if enforcement == Enforcement::Enforce && Self::count_providers(&after) == 0 {
			let had_provider = Self::count_providers(&before) > 0;
			let (consumers_before, consumers_after) =
				(Self::count_consumers(&before), Self::count_consumers(&after));
			if had_provider && consumers_after > 0 {
				return Err(DispatchError::ConsumerRemaining);
			}
			if consumers_after > consumers_before {
				return Err(DispatchError::NoProviders);
			}
		}

		// All hooks are called after the account is written, so they can access it.
		if after.any() {
			Account::<T>::insert(who, account);
			if before.any() {
				Ok(AccountStatus::Exists)
			} else {
				Self::on_created_account(who.clone());
				Ok(AccountStatus::Created)
			}
		} else {
			Account::<T>::remove(who);
			Self::on_killed_account(who.clone());
			if matches!(data_owner, DataOwner::Handler) {
				T::OnAccountDataDropped::on_account_data_dropped(who, account.data);
			}
			Ok(AccountStatus::Deleted)
		}
	}

	/// Like [`Self::update_references`] for changes that cannot fail.
	fn force_update_references(
		who: &T::AccountId,
		f: impl FnOnce(&mut AccountReferences),
	) -> AccountStatus {
		Self::update_references(who, Enforcement::Force, DataOwner::Handler, |references| {
			f(references);
			Ok(())
		})
		.unwrap_or_else(|_| {
			frame_support::defensive!("neither the closure nor a forced update can fail");
			AccountStatus::Exists
		})
	}

	/// The references to the account `who`.
	pub fn references(who: &T::AccountId) -> AccountReferences {
		Account::<T>::get(who).references
	}

	/// Whether anything references the account `who`, which means that it exists.
	pub fn is_referenced(who: &T::AccountId) -> bool {
		Self::references(who).any()
	}
}

/// Named references.
impl<T: Config> Pallet<T> {
	/// Whether `who` is referenced for `reason`.
	///
	/// This does not know about legacy references.
	pub fn has_reference(who: &T::AccountId, reason: impl Into<T::RuntimeReferenceReason>) -> bool {
		Self::references(who).named & Self::bit(reason.into()) != 0
	}

	/// Whether a reference of the given kind can be added to `who`.
	pub fn can_add_reference(who: &T::AccountId, kind: ReferenceKind) -> bool {
		kind.provides() || Self::count_providers(&Self::references(who)) > 0
	}

	/// Reference the account `who` for `reason`.
	///
	/// Does nothing if the reference is already there. Other than that, it can only fail if
	/// `reason` relies on the account, and the account has no provider.
	pub fn add_reference(
		who: &T::AccountId,
		reason: impl Into<T::RuntimeReferenceReason>,
	) -> Result<AccountStatus, DispatchError> {
		let bit = Self::bit(reason.into());
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			references.named |= bit;
			Ok(())
		})
	}

	/// Like [`Self::add_reference`], but does not require a provider.
	///
	/// See [`Enforcement::Force`].
	pub fn force_add_reference(
		who: &T::AccountId,
		reason: impl Into<T::RuntimeReferenceReason>,
	) -> AccountStatus {
		let bit = Self::bit(reason.into());
		Self::force_update_references(who, |references| references.named |= bit)
	}

	/// Remove the reference for `reason` from the account `who`.
	///
	/// Does nothing if the reference is not there. This can only fail if it is the last provider,
	/// and something relies on the account.
	pub fn remove_reference(
		who: &T::AccountId,
		reason: impl Into<T::RuntimeReferenceReason>,
	) -> Result<AccountStatus, DispatchError> {
		let bit = Self::bit(reason.into());
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			references.named &= !bit;
			Ok(())
		})
	}

	/// Like [`Self::remove_reference`], but if the reference is not there, then remove one legacy
	/// reference instead.
	///
	/// For pallets which used the legacy functions before. Must only be called by a pallet that
	/// knows from its own storage that it does reference the account.
	pub fn remove_reference_or_legacy(
		who: &T::AccountId,
		reason: impl Into<T::RuntimeReferenceReason>,
	) -> Result<AccountStatus, DispatchError> {
		let reason = reason.into();
		let bit = Self::bit(reason);
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			if references.named & bit != 0 {
				references.named &= !bit;
			} else {
				let legacy = Self::legacy_counter(references, reason.kind());
				if *legacy == 0 {
					log::error!(target: LOG_TARGET, "no reference to remove for {reason:?}");
				}
				legacy.saturating_dec();
			}
			Ok(())
		})
	}

	/// What is left of `references` without the named ones for `reasons`.
	pub fn without_references(
		mut references: AccountReferences,
		reasons: impl IntoIterator<Item = impl Into<T::RuntimeReferenceReason>>,
	) -> AccountReferences {
		for reason in reasons {
			references.named &= !Self::bit(reason.into());
		}
		references
	}

	/// Set or unset several references of `who` at once.
	///
	/// The rules only apply to the outcome. `data_owner` can only be [`DataOwner::Caller`] if the
	/// caller is the pallet that owns the account data.
	pub fn set_references<Reason: Into<T::RuntimeReferenceReason>, const N: usize>(
		who: &T::AccountId,
		changes: [(Reason, bool); N],
		enforcement: Enforcement,
		data_owner: DataOwner,
	) -> Result<AccountStatus, DispatchError> {
		Self::update_references(who, enforcement, data_owner, |references| {
			for (reason, set) in changes {
				let bit = Self::bit(reason.into());
				if set {
					references.named |= bit;
				} else {
					references.named &= !bit;
				}
			}
			Ok(())
		})
	}

	/// Turn one legacy reference to `who` into a named one.
	///
	/// Must only be called by a pallet that knows from its own storage that it does reference the
	/// account. If there is no legacy reference then one was lost, and this repairs it.
	///
	/// Returns `false` if the reference is already named.
	pub fn name_legacy_reference(
		who: &T::AccountId,
		reason: impl Into<T::RuntimeReferenceReason>,
	) -> bool {
		let reason = reason.into();
		let bit = Self::bit(reason);
		if Self::references(who).named & bit != 0 {
			return false;
		}
		Self::force_update_references(who, |references| {
			references.named |= bit;
			Self::legacy_counter(references, reason.kind()).saturating_dec();
		});
		true
	}

	fn legacy_counter(references: &mut AccountReferences, kind: ReferenceKind) -> &mut u16 {
		if kind.provides() {
			&mut references.legacy_providers
		} else {
			&mut references.legacy_consumers
		}
	}
}

/// Counted references.
impl<T: Config> Pallet<T> {
	fn check_can_add_items(
		references: &AccountReferences,
		amount: u16,
	) -> Result<u16, DispatchError> {
		let refuses = Self::iter_named(references)
			.any(|reason| reason.kind() == ReferenceKind::SystemOwned { accept_items: false });
		if refuses {
			return Err(DispatchError::Other("account does not accept items"));
		}
		if Self::count_providers(references) == 0 {
			return Err(DispatchError::NoProviders);
		}
		references
			.items
			.checked_add(amount)
			.filter(|items| RefCount::from(*items) <= T::MaxConsumers::max_items())
			.ok_or(DispatchError::TooManyConsumers)
	}

	/// Whether `amount` items can be added to the account `who`.
	pub fn can_add_items(who: &T::AccountId, amount: u16) -> bool {
		Self::check_can_add_items(&Self::references(who), amount).is_ok()
	}

	/// Count an item that relies on the account `who`.
	///
	/// The caller must store that the item is counted, and call [`Self::remove_item`] exactly once
	/// when the item is gone.
	pub fn add_item(who: &T::AccountId) -> DispatchResult {
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			references.items = Self::check_can_add_items(references, 1)?;
			Ok(())
		})
		.map(|_| ())
	}

	/// Undo [`Self::add_item`].
	pub fn remove_item(who: &T::AccountId) -> AccountStatus {
		Self::force_update_references(who, |references| {
			if references.items == 0 {
				log::error!(target: LOG_TARGET, "no item to remove");
			}
			references.items.saturating_dec();
		})
	}

	/// Turn one legacy consumer of `who` into an item. See [`Self::name_legacy_reference`].
	///
	/// Fails if the item cannot be counted.
	pub fn name_legacy_item(who: &T::AccountId) -> DispatchResult {
		Self::update_references(who, Enforcement::Force, DataOwner::Handler, |references| {
			references.items =
				references.items.checked_add(1).ok_or(DispatchError::TooManyConsumers)?;
			references.legacy_consumers.saturating_dec();
			Ok(())
		})
		.map(|_| ())
	}

	/// Count an item that keeps the account `who` alive, but that others cannot rely on.
	///
	/// The caller must store that the item is counted, and call [`Self::remove_sufficient_item`]
	/// exactly once when the item is gone.
	pub fn add_sufficient_item(who: &T::AccountId) -> Result<AccountStatus, DispatchError> {
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			references.sufficient_items = references
				.sufficient_items
				.checked_add(1)
				.ok_or(DispatchError::TooManyConsumers)?;
			Ok(())
		})
	}

	/// Undo [`Self::add_sufficient_item`].
	pub fn remove_sufficient_item(who: &T::AccountId) -> AccountStatus {
		Self::force_update_references(who, |references| {
			if references.sufficient_items == 0 {
				log::error!(target: LOG_TARGET, "no sufficient item to remove");
			}
			references.sufficient_items.saturating_dec();
		})
	}

	/// Turn one legacy sufficient of `who` into a sufficient item. See
	/// [`Self::name_legacy_reference`].
	///
	/// Fails if the item cannot be counted.
	pub fn name_legacy_sufficient_item(who: &T::AccountId) -> DispatchResult {
		Self::update_references(who, Enforcement::Force, DataOwner::Handler, |references| {
			references.sufficient_items = references
				.sufficient_items
				.checked_add(1)
				.ok_or(DispatchError::TooManyConsumers)?;
			references.legacy_sufficients.saturating_dec();
			Ok(())
		})
		.map(|_| ())
	}
}

/// Legacy references, which do not say who references the account.
impl<T: Config> Pallet<T> {
	/// Increment the unnamed provider reference counter on an account.
	#[deprecated = "Use a named reference of kind `Provider` with `add_reference` instead"]
	pub fn inc_providers(who: &T::AccountId) -> IncRefStatus {
		match Self::force_update_references(who, |r| r.legacy_providers.saturating_inc()) {
			AccountStatus::Created => IncRefStatus::Created,
			_ => IncRefStatus::Existed,
		}
	}

	/// Decrement the unnamed provider reference counter on an account.
	///
	/// This *MUST* only be done once for every time you called `inc_providers` on `who`.
	#[deprecated = "Use a named reference of kind `Provider` with `remove_reference` instead"]
	pub fn dec_providers(who: &T::AccountId) -> Result<DecRefStatus, DispatchError> {
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			if references.legacy_providers == 0 {
				log::error!(target: LOG_TARGET, "Unexpected underflow in reducing provider");
			}
			references.legacy_providers.saturating_dec();
			Ok(())
		})
		.map(Into::into)
	}

	/// Increment the unnamed self-sufficient reference counter on an account.
	#[deprecated = "Use `add_sufficient_item` instead"]
	pub fn inc_sufficients(who: &T::AccountId) -> IncRefStatus {
		match Self::force_update_references(who, |r| r.legacy_sufficients.saturating_inc()) {
			AccountStatus::Created => IncRefStatus::Created,
			_ => IncRefStatus::Existed,
		}
	}

	/// Decrement the unnamed sufficients reference counter on an account.
	///
	/// This *MUST* only be done once for every time you called `inc_sufficients` on `who`.
	#[deprecated = "Use `remove_sufficient_item` instead"]
	pub fn dec_sufficients(who: &T::AccountId) -> DecRefStatus {
		Self::force_update_references(who, |references| {
			if references.legacy_sufficients == 0 {
				log::error!(target: LOG_TARGET, "Unexpected underflow in reducing sufficients");
			}
			references.legacy_sufficients.saturating_dec();
		})
		.into()
	}

	/// Increment the unnamed consumer reference counter on an account.
	///
	/// The account `who`'s `providers` must be non-zero and the current number of unnamed consumers
	/// must be less than `MaxConsumers::max_consumers()` or this will return an error.
	#[deprecated = "Use a named reference of kind `Blocking` with `add_reference`, or `add_item`"]
	pub fn inc_consumers(who: &T::AccountId) -> Result<(), DispatchError> {
		Self::do_inc_consumers(who, T::MaxConsumers::max_consumers())
	}

	/// Increment the unnamed consumer reference counter on an account, ignoring the `MaxConsumers`
	/// limits.
	///
	/// The account `who`'s `providers` must be non-zero or this will return an error.
	#[deprecated = "Use a named reference of kind `Blocking` with `add_reference` instead"]
	pub fn inc_consumers_without_limit(who: &T::AccountId) -> Result<(), DispatchError> {
		Self::do_inc_consumers(who, RefCount::MAX)
	}

	fn do_inc_consumers(who: &T::AccountId, max: RefCount) -> Result<(), DispatchError> {
		Self::update_references(who, Enforcement::Enforce, DataOwner::Handler, |references| {
			if Self::count_providers(references) == 0 {
				return Err(DispatchError::NoProviders);
			}
			references.legacy_consumers = references
				.legacy_consumers
				.checked_add(1)
				.filter(|consumers| RefCount::from(*consumers) <= max)
				.ok_or(DispatchError::TooManyConsumers)?;
			Ok(())
		})
		.map(|_| ())
	}

	/// Decrement the unnamed consumer reference counter on an account. This *MUST* only be done
	/// once for every time you called `inc_consumers` on `who`.
	#[deprecated = "Use `remove_reference` or `remove_item` instead"]
	pub fn dec_consumers(who: &T::AccountId) {
		Self::force_update_references(who, |references| {
			if references.legacy_consumers == 0 {
				log::error!(target: LOG_TARGET, "Unexpected underflow in reducing consumer");
			}
			references.legacy_consumers.saturating_dec();
		});
	}

	/// The number of references that `who` has and that others can rely on.
	pub fn providers(who: &T::AccountId) -> RefCount {
		Self::count_providers(&Self::references(who))
	}

	/// The number of references that keep `who` alive, but that others cannot rely on.
	pub fn sufficients(who: &T::AccountId) -> RefCount {
		let references = Self::references(who);
		RefCount::from(references.legacy_sufficients)
			.saturating_add(references.sufficient_items.into())
	}

	/// The number of references that keep `who` alive.
	pub fn reference_count(who: &T::AccountId) -> RefCount {
		Self::providers(who).saturating_add(Self::sufficients(who))
	}

	/// The number of references that rely on the account `who`.
	pub fn consumers(who: &T::AccountId) -> RefCount {
		Self::count_consumers(&Self::references(who))
	}

	/// True if something relies on the account.
	pub fn is_provider_required(who: &T::AccountId) -> bool {
		Self::consumers(who) != 0
	}

	/// True if nothing relies on the account, or if it has more than one provider.
	pub fn can_dec_provider(who: &T::AccountId) -> bool {
		let references = Self::references(who);
		Self::count_consumers(&references) == 0 || Self::count_providers(&references) > 1
	}

	/// True if the account has at least one provider reference and adding `amount` unnamed consumer
	/// references would not take it above the the maximum.
	pub fn can_accrue_consumers(who: &T::AccountId, amount: u32) -> bool {
		let references = Self::references(who);
		Self::count_providers(&references) > 0 &&
			RefCount::from(references.legacy_consumers)
				.checked_add(amount)
				.map_or(false, |c| c <= T::MaxConsumers::max_consumers().min(u16::MAX.into()))
	}

	/// True if the account has at least one provider reference and fewer unnamed consumer
	/// references than the maximum.
	pub fn can_inc_consumer(who: &T::AccountId) -> bool {
		Self::can_accrue_consumers(who, 1)
	}
}

impl From<AccountStatus> for DecRefStatus {
	fn from(status: AccountStatus) -> Self {
		match status {
			AccountStatus::Created | AccountStatus::Exists => Self::Exists,
			AccountStatus::Deleted | AccountStatus::Missing => Self::Reaped,
		}
	}
}

#[cfg(test)]
mod tests {
	#![allow(deprecated)]

	use super::*;
	use crate::mock::{new_test_ext, Dropped, Killed, System, Test, TestReason::*};
	use frame_support::{assert_noop, assert_ok, hypothetically, traits::StoredMap};

	const ALICE: u64 = 1;

	fn exists() -> bool {
		Account::<Test>::contains_key(ALICE)
	}

	#[test]
	fn counters_decode_as_legacy_references() {
		// nonce, consumers, providers, sufficients, data
		let stored = (5u64, 3u32, 2u32, 1u32, 42u32).encode();
		let account = AccountInfo::<u64, u32>::decode(&mut &stored[..]).unwrap();
		assert_eq!(account, AccountInfo::from_legacy_counts(5, 3, 2, 1, 42));
		assert_eq!(account.references, AccountReferences::legacy(3, 2, 1));

		// Nothing else changes in storage.
		assert_eq!(account.encode(), stored);
		let full = AccountReferences {
			legacy_consumers: 1,
			items: 2,
			legacy_providers: 3,
			named: 4,
			legacy_sufficients: 5,
			sufficient_items: 6,
		};
		assert_eq!(full.encoded_size(), 12);
		assert_eq!(AccountReferences::max_encoded_len(), 12);
	}

	#[test]
	fn slots_are_as_configured() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Provider).unwrap();
			System::add_reference(&ALICE, Blocking).unwrap();
			System::add_reference(&ALICE, OpenPot).unwrap();
			let references = System::references(&ALICE);
			assert_eq!(references.named, 1 << 0 | 1 << 3 | 1 << 15);
			assert_eq!(System::named_references(&references), vec![Provider, Blocking, OpenPot]);
			check_slots::<Test>();
		});
	}

	#[test]
	fn named_reference_is_there_once() {
		new_test_ext().execute_with(|| {
			assert_eq!(System::add_reference(&ALICE, Provider), Ok(AccountStatus::Created));
			assert_eq!(System::add_reference(&ALICE, Provider), Ok(AccountStatus::Exists));
			assert_eq!(System::add_reference(&ALICE, OtherProvider), Ok(AccountStatus::Exists));
			assert_eq!(System::providers(&ALICE), 2);

			// Removing it more than once does not remove any other reference.
			assert_eq!(System::remove_reference(&ALICE, Provider), Ok(AccountStatus::Exists));
			assert_eq!(System::remove_reference(&ALICE, Provider), Ok(AccountStatus::Exists));
			assert!(System::has_reference(&ALICE, OtherProvider));
			assert_eq!(System::remove_reference(&ALICE, OtherProvider), Ok(AccountStatus::Deleted));
			assert_eq!(System::remove_reference(&ALICE, OtherProvider), Ok(AccountStatus::Missing));
		});
	}

	#[test]
	fn last_provider_cannot_leave_while_needed() {
		new_test_ext().execute_with(|| {
			assert_noop!(System::add_reference(&ALICE, Blocking), DispatchError::NoProviders);
			assert_noop!(System::add_item(&ALICE), DispatchError::NoProviders);
			System::add_sufficient_item(&ALICE).unwrap();
			assert_noop!(System::add_reference(&ALICE, Blocking), DispatchError::NoProviders);
			assert_noop!(System::add_item(&ALICE), DispatchError::NoProviders);

			System::add_reference(&ALICE, Provider).unwrap();
			hypothetically!({
				System::add_reference(&ALICE, Blocking).unwrap();
				assert_noop!(
					System::remove_reference(&ALICE, Provider),
					DispatchError::ConsumerRemaining
				);
				System::add_reference(&ALICE, OtherProvider).unwrap();
				assert_ok!(System::remove_reference(&ALICE, Provider));
			});
			hypothetically!({
				assert_ok!(System::add_item(&ALICE));
				assert_noop!(
					System::remove_reference(&ALICE, Provider),
					DispatchError::ConsumerRemaining
				);
				System::remove_item(&ALICE);
				assert_ok!(System::remove_reference(&ALICE, Provider));
			});
		});
	}

	#[test]
	fn account_is_deleted_with_the_last_reference() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Provider).unwrap();
			System::add_sufficient_item(&ALICE).unwrap();
			System::insert(&ALICE, 42).unwrap();
			System::inc_account_nonce(ALICE);

			assert_ok!(System::remove_reference(&ALICE, Provider));
			assert_eq!(System::account(ALICE).data, 42);
			assert!(Killed::get().is_empty() && Dropped::get().is_empty());

			assert_eq!(System::remove_sufficient_item(&ALICE), AccountStatus::Deleted);
			assert!(!exists());
			assert_eq!(Killed::get(), vec![ALICE]);
			assert_eq!(Dropped::get(), vec![(ALICE, 42)]);
		});
	}

	#[test]
	fn blocked_account_is_never_deleted() {
		new_test_ext().execute_with(|| {
			// Given: something relies on an account without a provider.
			System::add_sufficient_item(&ALICE).unwrap();
			System::force_add_reference(&ALICE, Blocking);

			// Then: it stays, even if nothing else is left.
			assert_eq!(System::remove_sufficient_item(&ALICE), AccountStatus::Exists);
			assert!(exists());
			// It can be changed, but nothing new can rely on it.
			assert_noop!(System::add_item(&ALICE), DispatchError::NoProviders);
			assert_ok!(System::add_reference(&ALICE, Provider));
			assert_noop!(
				System::remove_reference(&ALICE, Provider),
				DispatchError::ConsumerRemaining
			);
			assert_ok!(System::remove_reference(&ALICE, Blocking));
			assert_eq!(System::remove_reference(&ALICE, Provider), Ok(AccountStatus::Deleted));
		});
	}

	#[test]
	fn system_owned_account_decides_about_items() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, OpenPot).unwrap();
			assert_ok!(System::add_item(&ALICE));
			assert_noop!(
				System::remove_reference(&ALICE, OpenPot),
				DispatchError::ConsumerRemaining
			);
			System::remove_item(&ALICE);

			System::add_reference(&ALICE, Pot).unwrap();
			assert!(!System::can_add_items(&ALICE, 1));
			assert!(System::add_item(&ALICE).is_err());
			assert_ok!(System::remove_reference(&ALICE, OpenPot));
			assert_eq!(System::remove_reference(&ALICE, Pot), Ok(AccountStatus::Deleted));
		});
	}

	#[test]
	fn legacy_references_are_replaced_one_by_one() {
		new_test_ext().execute_with(|| {
			Account::<Test>::insert(
				ALICE,
				AccountInfo::from_legacy_counts(Default::default(), 3, 1, 1, 42),
			);
			assert!(System::name_legacy_reference(&ALICE, Provider));
			assert!(!System::name_legacy_reference(&ALICE, Provider));
			assert!(System::name_legacy_reference(&ALICE, Blocking));
			assert_ok!(System::name_legacy_item(&ALICE));
			assert_ok!(System::name_legacy_sufficient_item(&ALICE));

			// The totals are still the same, and one consumer is unexplained.
			assert_eq!(System::consumers(&ALICE), 3);
			assert_eq!(System::reference_count(&ALICE), 2);
			assert_eq!(System::references(&ALICE).legacy_consumers, 1);
			System::remove_item(&ALICE);
			assert_ok!(System::remove_reference(&ALICE, Blocking));
			assert_noop!(
				System::remove_reference(&ALICE, Provider),
				DispatchError::ConsumerRemaining
			);

			// Naming a reference that was not counted adds it.
			assert!(System::name_legacy_reference(&ALICE, OtherProvider));
			assert_eq!(System::providers(&ALICE), 2);
		});
	}

	#[test]
	fn missing_legacy_reference_does_not_delete_anything() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Provider).unwrap();
			assert_eq!(System::dec_providers(&ALICE), Ok(DecRefStatus::Exists));
			assert_eq!(System::dec_sufficients(&ALICE), DecRefStatus::Exists);
			System::dec_consumers(&ALICE);
			assert_eq!(System::remove_item(&ALICE), AccountStatus::Exists);
			assert_ok!(System::remove_reference_or_legacy(&ALICE, Blocking));
			assert!(System::has_reference(&ALICE, Provider));
			assert_eq!(System::reference_count(&ALICE), 1);
		});
	}

	#[test]
	fn items_and_legacy_consumers_have_separate_limits() {
		new_test_ext().execute_with(|| {
			System::add_reference(&ALICE, Provider).unwrap();
			let max = <<Test as Config>::MaxConsumers as ConsumerLimits>::max_consumers();
			for _ in 0..max * 2 {
				assert_ok!(System::add_item(&ALICE));
			}
			for _ in 0..max {
				assert_ok!(System::inc_consumers(&ALICE));
			}
			assert_noop!(System::inc_consumers(&ALICE), DispatchError::TooManyConsumers);
			assert_ok!(System::add_item(&ALICE));
			assert_ok!(System::add_reference(&ALICE, Blocking));

			// The counter does not wrap.
			Account::<Test>::mutate(ALICE, |a| a.references.items = u16::MAX);
			assert_noop!(System::add_item(&ALICE), DispatchError::TooManyConsumers);
			assert_noop!(System::name_legacy_item(&ALICE), DispatchError::TooManyConsumers);
		});
	}
}
