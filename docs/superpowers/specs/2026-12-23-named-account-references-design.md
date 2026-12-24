# Named account references

Status: draft for discussion, with a proof of concept in this branch. Nothing here is final.

## Why

An account in `frame_system` exists for as long as three numbers say so: `providers`, `sufficients`
and `consumers`. The numbers do not say who added them. That has a few consequences:

- When a number is wrong, nobody can tell which pallet is responsible, and there is no way to repair
  it.
- One pallet can release what another one counted.
- All consumers share one limit, although a hold and the balance of some asset are not equally
  important.
- "The account is gone" is decided in two places. `pallet-balances` removes the balance once it is
  below the existential deposit (ED), even if the account continues to exist. `frame_system` removes
  the account once nothing provides for it.

Reserves had the same problem, and holds solved it with a named reason. This does the same for the
references to an account.

## Goals

1. Every reference says why it is there, and only the pallet that placed it can remove it.
2. `frame_system` alone creates and deletes accounts, by one rule.
3. Things that anyone can send to an account never use up room that the account needs for itself.
4. Wrong counts of existing accounts can be repaired by anyone, without ever deleting an account by
   mistake.
5. An ordinary transfer does not become noticeably more expensive.

Not a goal: what happens to the nonce when an account is deleted and created again.

## How it works

### Kinds of references

| Reference | Keeps the account alive | Others can rely on it | How many | Example |
|---|---|---|---|---|
| Named, `Provider` | yes | yes | one per name | balance is at least the ED |
| Named, `Blocking` | relies on the account | – | one per name | held balance, session keys |
| Named, `SystemOwned` | yes | yes | one per name | an account that belongs to a pallet |
| Item | relies on the account | – | counted | balance of a non-sufficient asset |
| Sufficient item | yes | no | counted | balance of a sufficient asset |

A pallet declares its names like it declares hold reasons:

```rust
#[pallet::composite_enum]
pub enum ReferenceReason {
	#[codec(index = 0)]
	Keys,
}

impl AccountReference for ReferenceReason {
	fn kind(&self) -> ReferenceKind {
		ReferenceKind::Blocking
	}
}

// Placing it twice is the same as placing it once.
frame_system::Pallet::<T>::add_reference(who, ReferenceReason::Keys)?;
```

### Rules

1. The account is deleted when the last reference is gone, and not earlier.
2. The last provider cannot leave while something relies on the account.
3. Nothing new can rely on an account without a provider.
4. An account that already breaks rule 2 can still be changed. It is kept, not deleted.

`pallet-balances` no longer decides anything. Each time it writes a balance it reports two facts,
"has the ED" and "has something held or frozen", and `frame_system` applies the rules. The facts are
replaced each time rather than counted up and down, so they cannot drift.

If the ED is raised above the balance of an account, then the balance still counts until some of it is
taken. So a change of the ED does not make anything fail for existing accounts.

### Balance below the ED

The balance goes away exactly when the account does. An account that also exists for another reason,
such as a sufficient asset, can have less than the ED, can receive less than the ED, and can spend
all of it. When the other reason is gone, the rest is dropped as dust.

A runtime opts in with `type OnAccountDataDropped = Balances`. Without it, small balances are
dropped like today, because `frame_system` could not tell anybody about the rest.

### Where it is stored

In the same 80 bytes as today. Each of the three `u32` counters is split into two `u16`. The lower
half still means what it did, and the upper half, which is always zero today, has a new meaning:

| Bytes | Today | Lower half | Upper half |
|---|---|---|---|
| 4 to 8 | `consumers` | unnamed consumers | items |
| 8 to 12 | `providers` | unnamed providers | names, one bit each |
| 12 to 16 | `sufficients` | unnamed sufficients | sufficient items |

So every existing account is already valid, and all of its references are unnamed. No migration is
needed, no storage is added, and no additional key is read.

This assumes that no counter is above 65,535 today, which a runtime should check before it upgrades.

It also limits a runtime to 16 names. Which bit belongs to which name is part of the storage format, so
a runtime with persistent state lists it explicitly (`FixedReferenceSlots`), and an integrity test
ensures that every name has a bit of its own.

### Existing accounts

- **Balance**: named when the balance is first written, or by the existing call `upgrade_accounts`.
- **Everything else**: by a call of the pallet that placed the reference, for example
  `Assets::name_reference(id, who)`. The pallet checks its own storage, and turns one unnamed
  reference into its own. Anyone can call it, and it is free if it did something. Session keys are an
  exception if there is no key deposit, see the open questions.

The caller says which item to look at, because an account's assets cannot be listed on chain: they are
stored by asset first.

If the pallet finds that it should have a reference but none is counted, it is added. If something is
counted and nobody claims it, it stays, and keeps the account from being deleted. Only governance
could remove it.

### Limits

`MaxConsumers` only applies to the remaining unnamed consumers. Names need no limit, as there is at
most one of each. Items have a limit of their own, `ConsumerLimits::max_items`, which is as high as
the counter allows by default. Items never take room from anything else.

### Closing an account

Nothing new is needed for a first version. The owner batches `Assets::transfer_all` or
`Assets::refund` for each asset with a transfer of the whole balance. The transfer fails if something
still relies on the account. No asset is ever removed without the owner asking for it.

## Approaches considered

1. **Reuse the bytes of the counters** (chosen). No migration, no extra read, and wallets can decode
   every account at all times. In return there is a limit of 16 names, and items only show up as a
   total; the pallet that stores an item knows the details.
2. **A list of names and counts at the end of the account.** Everything is readable in one place, and
   there is no limit. But all accounts have to be converted at once: a decoder that expects the list
   fails on accounts which do not have it yet. It also makes every account larger.
3. **A separate map for the names.** Easy to add, but the numbers and the names can disagree, and
   creating or deleting an account needs another read and write.

## What the proof of concept contains

- `frame-support`: the `ReferenceReason` composite enum, for both runtime macros.
- `frame-system`: the rules above, in `references.rs`.
- `pallet-balances`, `pallet-assets`, `pallet-session`: converted.
- Asset Hub Westend: fixed slots, and small balances are kept.
- A second instance of `pallet-balances` with its own storage has its own names.
- The old functions are deprecated and act on the unnamed half. They should be removed in the end, which
  means converting the pallets that still use them. The deprecation warnings list them.

Not included: benchmarks of the two new calls, `prdoc`, conversion of the other pallets, a rule for
who may send balance to a `SystemOwned` account, and a call that closes an account.

## Open questions

1. **Are 16 names enough?** Asset Hub Westend uses 3 now, and would need about 10 with all pallets
   converted. There is unused space in `AccountData::flags`, but it belongs to `pallet-balances`.
2. **Should `OnAccountDataDropped` be mandatory?** It would remove the second dusting rule, but every
   runtime with `pallet-balances` would have to set it.
3. **One call to name references, or one per pallet?** One per pallet needs no new wiring, but wallets
   have to know them all.
4. **Fields of `AccountInfo`**: `consumers`, `providers` and `sufficients` are gone from the metadata.
   Tools that read them by name need an update. Those that only read `nonce` and `data` do not.
5. **Can small balances confuse anyone?** `can_deposit` and `can_withdraw` no longer report
   `BelowMinimum` and `ReducedToZero` for an account that exists for another reason.
6. **Several accounts for one validator**: if there is no key deposit, then `Session::name_reference`
   cannot tell which of them registered the keys. For now, only the account itself can call it then.
7. **"Only the pallet that placed it can remove it"** is a convention, like for holds. Any pallet that
   knows another pallet's reason could name it. Should the API enforce more?
