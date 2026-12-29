# Named account references

Status: draft for discussion, with a proof of concept in this branch. Nothing here is final.

## How it works today

`frame_system` stores this for every account:

```rust
struct AccountInfo {
	nonce: u32,
	consumers: u32,
	providers: u32,
	sufficients: u32,
	data: AccountData, // free, reserved and frozen balance
}
```

The three numbers in the middle decide whether the account exists. Any pallet can change them, with
functions like `inc_providers(who)` and `dec_consumers(who)`.

| Number | Meaning | Example |
|---|---|---|
| `providers` | Reasons to exist. Others can rely on them. | The free balance is at least the existential deposit (ED). |
| `sufficients` | Reasons to exist, but only for their own purpose. Others cannot rely on them. | The balance of a sufficient asset. |
| `consumers` | What relies on the account. Needs a provider, and prevents the last provider from leaving. | A hold, session keys, the balance of a non-sufficient asset. |

The account is deleted when `providers` and `sufficients` are both zero.

Independent of that, `pallet-balances` removes the balance of an account as dust if the free balance is
below the ED and nothing is held or frozen.

## Why change it

- **The numbers do not say who added them.** When one is wrong, nobody can tell which pallet is
  responsible, and there is no way to repair it.
- **One pallet can release what another one counted.**
- **All consumers share one limit**, `MaxConsumers`, although a hold and the balance of some asset are
  not equally important. Today, this is worked around by ignoring the limit in some places, such as
  [for locks](https://github.com/paritytech/polkadot-sdk/pull/9176). That is a crude way to say that
  one consumer matters more than another.
- **Two pallets have an opinion about whether an account should exist.** `pallet-balances` knows about
  holds and locks, and `frame_system` knows three numbers. If these do not match, then the two disagree,
  and nothing in the code prevents that. This is the most important point: the account of somebody who
  has a lock or a hold must never go away.

Reserves had the same problem, and holds solved it with a named reason. This does the same for the
references to an account.

## Goals

1. Every reference says why it is there, and only the pallet that placed it removes it.
2. `frame_system` alone creates and deletes accounts, by one rule, **which is in one function**.
3. What the chain or the owner needs, such as a hold, a lock or session keys, is treated differently
   from what anyone can send to an account, such as an unknown asset. The second kind never uses up
   room that the first kind needs.
4. Wrong numbers of existing accounts can be repaired by anyone, without ever deleting an account by
   mistake.
5. Accessing an account does not become noticeably more expensive. Every signed transaction reads the
   whole account for its nonce, and a transfer changes two of them. This assumes that balances are
   stored in `frame_system`, as in all our runtimes.
6. A new pallet cannot use the old way anymore.

Not a goal: what happens to the nonce when an account is deleted and created again.

## How it works then

### What is stored

The three numbers are replaced by a list of reasons, and how often each of them applies:

```rust
struct AccountInfo {
	nonce: u32,
	format: NamedFormat,  // tells it apart from an old account, 12 bytes
	data: AccountData,    // as before
	references: Vec<(RuntimeReferenceReason, Compact<u32>)>,
}
```

For example, somebody with a hold, session keys and three assets has:

```
Balances(ExistentialDeposit) x1, Balances(Encumbered) x1, Session(Keys) x1, Assets(Asset) x3
```

`RuntimeReferenceReason` is generated like `RuntimeHoldReason`. A pallet declares its reasons, and what
each of them means for the account:

```rust
#[pallet::composite_enum]
pub enum ReferenceReason {
	#[codec(index = 0)]
	Keys,
}

impl AccountReference for ReferenceReason {
	fn kind(&self) -> ReferenceKind {
		match self {
			Self::Keys => ReferenceKind::BlockingConsumer,
		}
	}
}
```

An ordinary account takes 84 bytes instead of 80. Each additional reason takes 3 bytes.

`format` is in the place of the three numbers, and exactly as large. Only its first 4 bytes are needed.
The other 8 are there so that `nonce` and `data` stay where they were: many tools have the old layout
built in, and they still read the right balance.

### What a reason can mean

These are all kinds of references, and there are no others:

| Kind | Keeps the account alive | Relies on the account | How often | Was |
|---|---|---|---|---|
| `Provider` | yes | | once per reason | `providers` |
| `SystemProvider` | yes | | once per reason | `providers` |
| `Sufficient` | yes | | counted | `sufficients` |
| `BlockingConsumer` | | yes | once per reason | `consumers` |
| `EvictableConsumer` | | yes | counted | `consumers` |

- **`Provider`**: a reason to exist that others can rely on. The free balance is at least the ED, or the
  account has delegated all that it has.
- **`SystemProvider`**: the account was created by a pallet, and only that pallet controls it, like the pot
  of a crowdloan. It needs no balance, its balance is never dropped as dust, and the pallet decides
  whether others can place `EvictableConsumer` references on it. A multisig, a pure proxy or a contract is not
  `SystemProvider`, since a user controls it.
- **`Sufficient`**: a reason to exist that only pays for itself, like the balance of a sufficient asset.
- **`BlockingConsumer`**: the account or the chain needs the account to exist, like for a hold, a lock or session
  keys. There is no limit, since there is at most one for each reason.
- **`EvictableConsumer`**: anyone can place it on the account, like the balance of a non-sufficient asset. The
  number is limited by `MaxEvictable`, which was called `MaxConsumers` and applied to everything.

### Rules

1. The account is deleted if and only if the last reference is gone, and in **no other circumstance**.
2. The last provider (`Provider` or `SystemProvider`) cannot be removed while anything relies on the
   account.
3. A `BlockingConsumer` or `EvictableConsumer` reference can only be added to an account that has a provider.

Whether "something relies on the account" follows from the list alone: there is at least one reason of
kind `BlockingConsumer` or `EvictableConsumer` in it.

All of this is in `substrate/frame/system/src/references.rs`. `update_references` is the only function
that creates or deletes an account, and `ensure_transition` is the only one that knows rules 2 and 3.
Both are short, and these are the ones to review most carefully.

### What `pallet-balances` does

Today, `pallet-balances` takes part in deciding whether an account exists. Each time it writes a balance,
it compares the old and the new one, and derives from the difference what to do:

- The free balance was below the ED and now is not: call `inc_providers`. The other way around: call
  `dec_providers`, which deletes the account if this was the last one.
- Something is held or frozen now, and nothing was before: call `inc_consumers`. The other way around:
  call `dec_consumers`.
- The free balance is below the ED, and nothing is held or frozen: remove the balance, no matter whether
  the account continues to exist.

This only works if each step up is followed by exactly one step down. For example, the ED is raised above
the balance of an account, and then the owner transfers everything away. The balance was below the new ED
before and after the transfer, so there is no step down. The provider stays forever, and nothing can tell
that it is one too many.

With this change, it only reports two facts about the new balance: "has the ED" and "has something held or
frozen". There is no comparison with the old one, and no counting. Each report replaces the previous one,
so a wrong state is corrected the next time that the balance changes. What follows from the two facts for
the account is decided in `frame_system`, by the rules above.

### If a pallet is removed from the runtime

Accounts store the reason as two bytes, the pallet index and the index of the reason. If the runtime
does not know them anymore, then the reference stays and counts as `BlockingConsumer`. Without this, the whole
account could not be decoded, and would look empty.

### Balances below the existential deposit

An account can exist without having the ED, for example because it has a sufficient asset. What should
happen if its owner then has a free balance that is above zero, but below the ED?

Today, `pallet-balances` removes such a balance. It is called dust, and the runtime decides where it goes,
for example to the treasury. The account itself stays, because of the asset. This change makes it
possible to do something else: the balance could stay as long as the account exists. The two options are:

| | Remove the balance | Let the balance stay |
|---|---|---|
| Owner of the account | Loses less than the ED | Can still use it |
| Wallets | No change | See balances below the ED |
| `can_deposit`, `can_withdraw` | No change | Have new outcomes |
| Runtime | No change | Has to define what happens to the balance when the account is deleted because of another pallet |
| Can another pallet cause that an account with a balance is deleted? | **No** | Yes |

**The proposal is to remove the balance, as today.** The reason is the last row. If every balance above
zero is itself a reason to reference the account, then an account never contains a balance when it is
deleted, no matter which pallet removed the last reference. So there is no balance that could get lost, or
that somebody has to take care of. This is worth more than letting an owner keep less than the ED.

It also does not weaken the main goal. That goal is that an _account_ is never deleted by mistake, and
removing dust does not delete an account.

There are two cases in which a balance below the ED stays. The function `can_be_below_ed` decides about
both, and `can_deposit` allows it as well:

- The account has a `SystemProvider`, so it does not need the ED. Anyone can send balance to it, like to
  any other account, and there is no limit on how much.
- The ED was raised above the balance of an account. Then the balance still counts as if it was enough,
  until some of it is taken. So a change of the ED does not make anything fail for existing accounts.

There are also two small changes to what an owner can do, since `frame_system` now knows why an account
exists:

- **A free balance that is already below the ED can be spent.** An account can be in this state when
  something is held, and it exists for another reason than its balance, such as a delegation. Today, a
  transfer of what is left fails with `Frozen` or `FundsUnavailable`, since `pallet-balances` always wants
  to keep one ED for the account, even if the balance is no longer what keeps it alive.
- **The ED has to stay if something relies on the account that was not counted before.** On a few old
  accounts, a reference is missing, such as the one for session keys. These accounts get it back with their
  names. Their owner has to remove the session keys first, and can take the rest of the balance after that.

## Existing accounts

Old accounts stay valid. `AccountInfo` has its own `Decode`: `format` is in the place of `consumers`, and
its value is one that the number of consumers never had. If it is there, the account has names.
Otherwise it is an old one.

An old account gets its names from **one function**, `name_references` in
`substrate/frame/system/src/naming.rs`:

1. It turns the three numbers into three reasons of `frame_system` itself: `UnnamedConsumer`,
   `UnnamedProvider` and `UnnamedSufficient`. They mean "nobody knows why".
2. It asks each pallet in a list which references it has placed on this account. Each answer replaces one
   of the unnamed ones.
3. If a pallet should have a reference, but no unnamed one is left, then it was lost, and it gets added.
4. What nobody claims stays unnamed, and keeps the account from being deleted. Only governance could
   remove it.

The list is part of the config of `frame_system`, so there is one place that knows about all pallets, but
each pallet only knows about itself:

```rust
impl frame_system::Config for Runtime {
	type ReferenceNaming = (Balances, Assets, ForeignAssets, Session, Nfts, DelegatedStaking, ..);
}
```

This is **a lazy migration**. An account gets its names when it is used the next time, or when anyone
calls `System::poke_account(who, hints)` for it.

The hints are for what cannot be found by the account. For example, assets are stored by asset first, so
the caller has to say which ones to look at. Wrong or missing hints do no harm, and the call can be
repeated. `Default` means no hints.

Things to know about this:

- **A chain with many accounts should not rely on the lazy way alone.** The first use of an old account
  reads about one more key for each pallet in the list, and no weight accounts for it. A multi-block
  migration can call the same function for all accounts, right after the upgrade. Both ways can be used
  together, and each chain decides. The two Asset Hubs have
  about 1.97 million and 0.42 million accounts, and a migration over all of them was done before, for
  the address mapping of `pallet-revive`.
- **Tools** which decode accounts by the metadata cannot decode an old account anymore. They fail, and do
  not read a wrong balance. After a migration of all accounts, this is no longer relevant. Tools which
  have the old layout built in can read the nonce and the balance of all accounts. The view function
  `System::account_details(who)` works for all accounts, and does not depend on how they are stored.
- **Order of changes**: a pallet has to change the reference first, and its own storage second.
  Otherwise, an old account that gets its names in between looks as if the pallet had no reference.

The old functions and the old way to count are **deleted**, and all pallets in this repository are
converted. What is left of them is in `naming.rs`, and can be deleted once a chain has no old accounts.
Tests can add an unnamed reference, but this is not available when compiling for a runtime.

### What if a pallet changes a reference of an old account?

The account gets its names first, and the change comes after that. So it matters whether the pallet is
in `ReferenceNaming`, since only then its earlier references are recognized. Say an account from before
the upgrade has two consumers, session keys and something else:

| The session pallet.. | is listed | is not listed |
|---|---|---|
| adds its first reference to the account | Added | Added |
| adds a reference that it has already placed before the upgrade | No change: the old one got the name `Keys` | Added, and the old one stays as `UnnamedConsumer`. **One too many** |
| removes a reference that it has placed before the upgrade | The old one gets the name `Keys`, and is removed | Nothing is removed, since there is no `Keys`. The old one stays as `UnnamedConsumer`. **One too many** |

If a pallet is missing in the list, the account can end up with one reference too many, which means that
it cannot be deleted. It never ends up with one too few. Adding the pallet to the list later repairs
this, as long as the pallet has not removed its part yet.

**So every chain with existing accounts has to set `ReferenceNaming`, and list every pallet that implements
`NameReferences`.** The default is an empty list, which is meant for tests and new chains. A chain that
keeps the default still works, and nobody loses anything, but its old accounts are never deleted. The old
functions do not come back this way: a pallet outside of this repository that uses them has to be
converted.

## Future: closing an account

A long-term goal is one call that closes any account, wherever that is possible. This is a follow-up, but
the design has to allow it.

With names, `frame_system` knows which pallets to ask. Each pallet would say how to remove its reference:

```rust
trait CloseAccount<AccountId> {
	/// Remove whatever the reference for `reason` stands for. An error if that is not possible.
	fn close(who: &AccountId, reason: ReferenceReason) -> DispatchResult;
}

// For example, in the session pallet:
fn close(who: &AccountId, reason: ReferenceReason) -> DispatchResult {
	match reason {
		ReferenceReason::Keys => Self::do_purge_keys(who), // also releases the deposit
	}
}
```

`System::close_account(dest, hints)` goes through the list of the account, asks each pallet, and
transfers the balance in the end. It fails if anything is left that relies on the account. A contract
always refuses. The hints are the same as above, to find the assets.

The same could remove accounts whose reason to exist is gone, without anybody asking for it. For example,
an account that only existed because of a sufficient asset, and used it to pay a storage deposit for a
proxy: when the asset is gone, the pallet can be asked to remove the proxy. Whether that is allowed has
to be a property of the reason, like its kind.

Until then, the owner can batch `Assets::transfer_all` or `Assets::refund` for each asset with a transfer
of the whole balance. The transfer fails if something still relies on the account.

## Alternatives considered

**Reuse the bytes of the three numbers.** This was the first version of this draft. Each `u32` is split
into two `u16`: one still has the old number, and the other one has something new. Every account can be
decoded at all times, by the runtime and by tools, and no migration is needed. But it can only have 16
reasons in a runtime: one `u16` has to say which reasons apply, so each reason is a single bit in it.
The pallets of Asset Hub Westend already declare 16, so there would be no room for another one. Which bit
belongs to which reason also has to be listed by hand for each runtime, and never change. And there is only
one number for all assets together. It is a cheap format that will not last.

**A separate map for the names.** The account itself does not change. But the numbers and the names can
disagree, which is what this is meant to prevent, and creating or deleting an account needs another read
and write.

**One pallet that knows how to migrate everything in a runtime**, instead of asking each pallet. It would
be easier to write for Asset Hub, but other teams could not use it.

## What the proof of concept contains

All pallets in this repository that used the old functions are converted:

| Pallet | Reason | Kind |
|---|---|---|
| `frame-system` | `UnnamedConsumer`, `UnnamedProvider`, `UnnamedSufficient` | only for old accounts |
| `pallet-balances` | `ExistentialDeposit` | `Provider` |
| | `Encumbered` | `BlockingConsumer` |
| `pallet-assets` | `Asset` | `EvictableConsumer` |
| | `SufficientAsset` | `Sufficient` |
| `pallet-session` | `Keys` | `BlockingConsumer` |
| `pallet-nfts`, `pallet-uniques` | `OwnershipAcceptance` | `EvictableConsumer` |
| `pallet-delegated-staking` | `Delegator` | `Provider` |
| | `ProxyDelegator` | `SystemProvider` |
| `pallet-revive` | `Contract` | `Provider` |
| `pallet-asset-conversion` | `Swap` | `Sufficient` |
| `pallet-bulletin-transaction-storage` | `Authorization`, `Authorizer` | `Provider` |
| `pallet-broker` | `Pot` | `SystemProvider` |
| `pallet-staking-async` | `EraPot` | `SystemProvider` |
| crowdloan | `Fund` | `SystemProvider` |
| on-demand parachains | `Pot` | `SystemProvider` |

`pallet-staking`, `pallet-nomination-pools`, `pallet-recovery` and `pallet-ah-ops` only remove old
references in their own migrations. One difference in `pallet-ah-ops`: when it moves an account, the
unknown references are not added to the new account, since what they stand for is not moved either. If the
old account still has an asset, then the ED stays there.

Many other pallets have an account of their own and keep it alive with a balance, for example treasury,
bounties and the reward accounts of nomination pools. They work as before, and could become
`SystemProvider` one by one.

Asset Hub Westend is configured like a production runtime. Not included: benchmarks, `prdoc`, and the
migration over all accounts.

## Before this can be merged

1. **A multi-block migration** that gives names to all accounts. This will be shipped next to the lazy
   migration, and each chain decides which one it uses.
2. **Convert the tests.** Many tests still use helpers like `add_test_provider`, which add a reference
   without a name. They should use a real reason, and then the helpers can be removed. This is about 110
   uses in 30 files.
3. **Benchmarks**, at least for `System::poke_account`, which has no weight for now.
4. **`ReferenceNaming` for all runtimes** in this repository. Only Asset Hub Westend, Westend and the node
   runtime have it.
5. **`prdoc`**, with the migration guides, and with a notice about a later release: the support for
   accounts that were not upgraded since 2023 (`ensure_upgraded` in `pallet-balances`) will be removed. On
   2026-12-22, there were 205 of them on Asset Hub Polkadot, and 38,775 on Asset Hub Kusama. Anyone can
   upgrade them with `Balances::upgrade_accounts`.
