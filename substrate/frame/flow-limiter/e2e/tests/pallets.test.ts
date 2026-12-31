// The lanes of three pallets, under load: PSM (mint is leaky, redeem is a breaker), staking and
// nomination pools.

import { afterAll, beforeAll, expect, test } from "bun:test";
import { Enum } from "polkadot-api";
import {
	account,
	alice,
	asRoot,
	assetHub,
	breaker,
	disconnect,
	laneState,
	Leaky,
	mustSucceed,
	relayBlockAt,
	reset,
	setLimits,
	submit,
	submitAll,
	until,
	used,
	view,
	WND,
	type Account,
	type Included,
} from "../src/chains";

const { api } = assetHub;
const id = (who: Account) => Enum("Id", who.address);
const all = (calls: any[]) => api.tx.Utility.batch_all({ calls: calls.map((c) => c.decodedCall) });

// Two assets of a PSM: USDT is swapped for dotUSD, one to one.
const run = Date.now() % 1_000_000;
const [USDT, DOTUSD] = [1_000_000 + run, 2_000_000 + run];
const UNIT = 10n ** 6n;
const asset = (index: number) => ({
	parents: 0,
	interior: Enum("X2", [Enum("PalletInstance", 50), Enum("GeneralIndex", BigInt(index))]),
});
const swap = (amount: bigint) => ({
	internal_asset: asset(DOTUSD),
	external_asset: asset(USDT),
	max_fee: 1_000_000,
	amount: amount * UNIT,
});
const mint = (amount: bigint) => {
	const { amount: external_amount, ...rest } = swap(amount);
	return api.tx.Psm.mint({ ...rest, external_amount });
};
const redeem = (amount: bigint) => {
	const { amount: internal_amount, ...rest } = swap(amount);
	return api.tx.Psm.redeem({ ...rest, internal_amount });
};

const MINT = Enum("Psm", Enum("Mint", asset(DOTUSD)));
const REDEEM = Enum("Psm", Enum("Redeem", asset(DOTUSD)));
const STAKING = Enum("Staking", Enum("Withdraw"));
const POOLS = Enum("NominationPools", Enum("Withdraw"));

const users = Array.from({ length: 8 }, (_, i) => account(`//spam//${i}`));
const whale = account(`//whale//${run}`);
const stakers = ["a", "b", "c"].map((name) => account(`//staker//${run}//${name}`));

const eventsOf = (included: Included, pallet: string) =>
	included.events.filter((e) => e.pallet === pallet).map((e) => e.name);
const errors = (results: Included[]) => [...new Set(results.filter((r) => !r.ok).map((r) => r.error))];

beforeAll(async () => {
	const [owner, everyone] = [alice, [...users, whale]];
	const reserve = await view(api.view.Psm.reserve_account(asset(DOTUSD), { at: "finalized" }));
	await mustSucceed(
		all([
			...[USDT, DOTUSD].flatMap((index) => [
				api.tx.Assets.create({ id: index, admin: id(owner), min_balance: 1n }),
				api.tx.Assets.set_metadata({
					id: index,
					name: new TextEncoder().encode(index === USDT ? "Tether" : "dotUSD"),
					symbol: new TextEncoder().encode(index === USDT ? "USDT" : "dotUSD"),
					decimals: 6,
				}),
			]),
			...everyone.flatMap((who) => [
				api.tx.Balances.transfer_allow_death({ dest: id(who), value: 100n * WND }),
				api.tx.Assets.mint({ id: USDT, beneficiary: id(who), amount: 20_000n * UNIT }),
			]),
			...stakers.map((who) =>
				api.tx.Balances.transfer_allow_death({ dest: id(who), value: 1_000n * WND })
			),
			// The account that will hold the USDT has to exist.
			api.tx.Balances.transfer_allow_death({ dest: Enum("Id", reserve), value: WND }),
			api.tx.Psm.create_psm({
				internal_asset: asset(DOTUSD),
				full_admin: Enum("system", Enum("Signed", owner.address)),
				emergency_admin: Enum("system", Enum("Signed", owner.address)),
				fee_destination: owner.address,
				max_debt: 1_000_000n * UNIT,
				min_swap_amount: UNIT,
			}),
			api.tx.Psm.add_external_asset({
				internal_asset: asset(DOTUSD),
				external_asset: asset(USDT),
			}),
			api.tx.Psm.set_asset_ceiling_weight({
				internal_asset: asset(DOTUSD),
				external_asset: asset(USDT),
				weight: 1_000_000,
			}),
			// Without fees, so that amounts are round.
			...[api.tx.Psm.set_minting_fee, api.tx.Psm.set_redemption_fee].map((setFee) =>
				setFee({ internal_asset: asset(DOTUSD), external_asset: asset(USDT), fee: 0 })
			),
		]),
		owner
	);
	// Before there are limits, everyone gets dotUSD, and the whale more than will fit in one.
	await Promise.all([
		mustSucceed(mint(10_000n), whale),
		...users.map((who) => mustSucceed(mint(100n), who)),
	]);

	await setLimits([
		{ lane: MINT, windows: [{ cap: 1_000n * UNIT, window: 100 }], mode: Leaky },
		{
			lane: REDEEM,
			windows: [
				{ cap: 1_000n * UNIT, window: 100 },
				{ cap: 3_000n * UNIT, window: 1_000 },
			],
			mode: breaker(80),
		},
		{ lane: STAKING, windows: [{ cap: 500n * WND, window: 1_000 }], mode: Leaky },
		{ lane: POOLS, windows: [{ cap: 100n * WND, window: 1_000 }], mode: breaker(100) },
	]);
}, 300_000);

afterAll(disconnect);

test("spam on a leaky lane passes the cap and what comes back, and no more", async () => {
	// When: 8 accounts try to mint 4,000 dotUSD in total, 100 at a time.
	const results = (
		await Promise.all(users.map((who) => submitAll(Array(5).fill(mint(100n)), who)))
	).flat();

	// Then: what does not fit is refused, for that reason only.
	expect(errors(results)).toEqual(["FlowLimiter.LimitReached"]);

	// Then: at most `cap * (1 + t / window)` went through, and all of the cap was usable.
	const passed = results.filter((r) => r.ok);
	const minted = BigInt(passed.length) * 100n * UNIT;
	const blocks = await Promise.all(passed.map((r) => relayBlockAt(r.block.hash)));
	const period = BigInt(Math.max(...blocks) - Math.min(...blocks));
	const cap = 1_000n * UNIT;
	expect(minted).toBeGreaterThanOrEqual(cap);
	expect(minted).toBeLessThanOrEqual(cap + (cap * period) / 100n);

	// Then: it is not a breaker, so it takes more as soon as something came back.
	expect((await laneState(MINT))!.tripped).toBeFalse();
	await until("10% to come back", async () => (await used(MINT))[0]! <= 900n * UNIT);
	await mustSucceed(mint(100n), users[0]!);
}, 300_000);

test("one redemption above the cap trips the breaker, and moves nothing", async () => {
	// When
	const refused = await submit(redeem(5_000n), whale);

	// Then: the extrinsic fails, and still trips the lane.
	expect(refused.error).toBe("FlowLimiter.LimitReached");
	expect(eventsOf(refused, "FlowLimiter")).toEqual(["Tripped"]);
	expect(eventsOf(refused, "Psm")).toEqual([]);
	expect(await used(REDEEM)).toEqual([0n, 0n]);

	// Then: it is closed for everyone, and other lanes are not.
	const others = await Promise.all(users.slice(0, 3).map((who) => submit(redeem(1n), who)));
	expect(errors(others)).toEqual(["FlowLimiter.Tripped"]);
	expect((await laneState(MINT))!.tripped).toBeFalse();

	// When
	await reset(REDEEM);

	// Then
	await mustSucceed(redeem(10n), users[0]!);
}, 300_000);

test("many small redemptions trip the breaker at 80%", async () => {
	// Given
	await reset(REDEEM);

	// When: 20 times 100.
	const results = await submitAll(Array(20).fill(redeem(100n)), whale);

	// Then: the 8th reaches 80% of the cap, or the 9th if some capacity came back in the meantime.
	// It goes through, and is the last one.
	const passed = results.filter((r) => r.ok);
	expect([8, 9]).toContain(passed.length);
	expect(passed.map((r) => eventsOf(r, "FlowLimiter").length)).toEqual([
		...Array(passed.length - 1).fill(0),
		1,
	]);
	expect(errors(results)).toEqual(["FlowLimiter.Tripped"]);
}, 300_000);

test("a refusal within a batch that succeeds trips the breaker", async () => {
	// Given
	await reset(REDEEM);

	// When
	const batch = await submit(
		api.tx.Utility.force_batch({
			calls: [redeem(5_000n).decodedCall, api.tx.System.remark({ remark: new Uint8Array() }).decodedCall],
		}),
		whale
	);

	// Then
	expect(batch.ok).toBeTrue();
	expect(eventsOf(batch, "FlowLimiter")).toEqual(["Tripped"]);
	expect((await laneState(REDEEM))!.tripped).toBeTrue();
}, 300_000);

test("withdrawals from staking and pools are limited, each by its own lane", async () => {
	const [a, b, c] = stakers as [Account, Account, Account];
	const bond = (value: bigint) => [
		api.tx.Staking.bond({ value, payee: Enum("Stash") }),
		api.tx.Staking.unbond({ value }),
	];
	const { NominationPools } = api.tx;

	// Given: two stakers unbond 300 each, and a pool member unbonds 150.
	const pool = (await api.query.NominationPools.LastPoolId.getValue({ at: "finalized" })) + 1;
	await Promise.all([
		mustSucceed(all(bond(300n * WND)), a),
		mustSucceed(all(bond(300n * WND)), b),
		mustSucceed(
			NominationPools.create({ amount: 300n * WND, root: id(c), nominator: id(c), bouncer: id(c) }),
			c
		),
	]);
	const member = account(`//member//${run}`);
	await mustSucceed(
		api.tx.Balances.transfer_allow_death({ dest: id(member), value: 200n * WND }),
		alice
	);
	await mustSucceed(NominationPools.join({ amount: 150n * WND, pool_id: pool }), member);
	await mustSucceed(
		NominationPools.unbond({ member_account: id(member), unbonding_points: 150n * WND }),
		member
	);

	// Given: the bonding period is over. The chain would take hours, so root moves the era.
	const { index } = (await api.query.Staking.ActiveEra.getValue({ at: "finalized" })) ?? { index: 0 };
	const era = Buffer.alloc(5);
	era.writeUInt32LE(index + 10);
	const key = await api.query.Staking.ActiveEra.getKey();
	await asRoot([api.tx.System.set_storage({ items: [[toBytes(key), new Uint8Array(era)]] })]);

	// When: both stakers withdraw. Only one fits in 500.
	const withdraw = api.tx.Staking.withdraw_unbonded({ num_slashing_spans: 0 });
	await mustSucceed(withdraw, a);
	expect((await submit(withdraw, b)).error).toBe("FlowLimiter.LimitReached");

	// When: the pool member withdraws 150, of the 100 for pools.
	const fromPool = await submit(
		NominationPools.withdraw_unbonded({ member_account: id(member), num_slashing_spans: 0 }),
		member
	);

	// Then: the breaker of the pools trips. Nothing is counted for staking, which only counts what
	// leaves it for the account of a staker.
	expect(fromPool.error).toBe("FlowLimiter.LimitReached");
	expect(eventsOf(fromPool, "FlowLimiter")).toEqual(["Tripped"]);
	expect((await laneState(POOLS))!.tripped).toBeTrue();
	expect((await laneState(STAKING))!.tripped).toBeFalse();
	expect((await laneState(STAKING))!.windows[0]!.noted).toBe(300n * WND);
}, 300_000);

const toBytes = (hex: string) => new Uint8Array(Buffer.from(hex.slice(2), "hex"));
