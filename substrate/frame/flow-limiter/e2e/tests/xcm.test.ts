// The XCM lanes: which moves of the native token are counted, and what happens to messages from
// other chains that go over a limit.

import { afterAll, beforeAll, expect, test } from "bun:test";
import { Enum } from "polkadot-api";
import {
	account,
	accountLocation,
	alice,
	asRoot,
	assetHub,
	bob,
	breaker,
	disconnect,
	free,
	laneState,
	Leaky,
	mustSucceed,
	openChannels,
	parachain,
	parked,
	Penpal,
	penpal,
	Relay,
	relay,
	RELAY_TOKEN,
	release,
	reset,
	resetAndRelease,
	setLimits,
	siblingAccount,
	sleep,
	submit,
	submitAll,
	until,
	used,
	WND,
	wnd,
	type Account,
	type Included,
} from "../src/chains";

const { api } = assetHub;
const V5 = (value: any) => Enum("V5", value);

const WITHDRAW = Enum("PolkadotXcm", Enum("Withdraw", RELAY_TOKEN));
const DEPOSIT = Enum("PolkadotXcm", Enum("Deposit", RELAY_TOKEN));
const RELEASE_TO_PENPAL = Enum(
	"PolkadotXcm",
	Enum("ReserveRelease", { asset: RELAY_TOKEN, holder: parachain(2000) })
);

const run = Date.now() % 1_000_000;
/** A new account, so that its balance is what the test sent to it. */
const fresh = (name: string) => account(`//xcm//${run}//${name}`);

const teleportArgs = (dest: any, to: Account, amount: bigint) => ({
	dest: V5(dest),
	beneficiary: V5(accountLocation(to)),
	assets: V5([wnd(amount)]),
	fee_asset_item: 0,
	weight_limit: Enum("Unlimited"),
});

/** From Penpal to Asset Hub. Asset Hub takes it out of the account that holds Penpal's reserves. */
const fromPenpalTx = (to: Account, amount: bigint) =>
	penpal.api.tx.PolkadotXcm.transfer_assets_using_type_and_then({
		dest: V5(parachain(1000)),
		assets: V5([wnd(amount)]),
		assets_transfer_type: Enum("DestinationReserve"),
		remote_fees_id: V5(RELAY_TOKEN),
		fees_transfer_type: Enum("DestinationReserve"),
		custom_xcm_on_dest: V5([
			Enum("DepositAsset", {
				assets: Enum("Wild", Enum("All")),
				beneficiary: accountLocation(to),
			}),
		]),
		weight_limit: Enum("Unlimited"),
	});
const fromPenpal = (to: Account, amount: bigint) => mustSucceed(fromPenpalTx(to, amount), alice, penpal);

/** From the relay chain to Asset Hub, a teleport. */
const fromRelay = (to: Account, amount: bigint) =>
	mustSucceed(
		relay.api.tx.XcmPallet.limited_teleport_assets({
			...teleportArgs({ parents: 0, interior: Enum("X1", Enum("Parachain", 1000)) }, to, amount),
			assets: V5([{ id: { parents: 0, interior: Enum("Here") }, fun: Enum("Fungible", amount) }]),
		}),
		alice,
		relay
	);

/** From Asset Hub to the relay chain, a teleport. */
const toRelay = (to: Account, amount: bigint) =>
	api.tx.PolkadotXcm.limited_teleport_assets(
		teleportArgs({ parents: 1, interior: Enum("Here") }, to, amount)
	);

const execute = (instructions: any[]) =>
	api.tx.PolkadotXcm.execute({
		message: V5(instructions),
		max_weight: { ref_time: 100_000_000_000n, proof_size: 2_000_000n },
	});

const all = Enum("Wild", Enum("AllCounted", 1));
const noted = async (lane: any) => (await laneState(lane))!.windows[0]!.noted;
const tripped = async (lane: any) => (await laneState(lane))!.tripped;
/** Wait for `count` more messages of a chain to be parked than those in `before`. */
const newlyParked = (from: any, before: number[], count: number) =>
	until(`${count} messages to be parked`, async () => {
		const now = (await parked(from)).filter((index) => !before.includes(index));
		return now.length >= count && now;
	});
const arrives = (who: Account, atLeast: bigint) =>
	until(`${atLeast / WND} WND to arrive`, async () => {
		return (await free(assetHub, who.address)) > atLeast;
	});
const eventsOf = (included: Included, pallet: string) =>
	included.events.filter((e) => e.pallet === pallet).map((e) => e.name);

beforeAll(async () => {
	await openChannels();
	// Limits that are left from an earlier run.
	await asRoot(
		[WITHDRAW, DEPOSIT, RELEASE_TO_PENPAL].map((lane) =>
			api.tx.FlowLimiter.set_limit({ lane, limit: undefined })
		)
	);
	// Given: Penpal has 2,000 WND, all Alice's, that Asset Hub holds the reserves of.
	await Promise.all([
		mustSucceed(
			api.tx.Balances.transfer_allow_death({
				dest: Enum("Id", siblingAccount(2000)),
				value: 2_000n * WND,
			}),
			alice
		),
		mustSucceed(
			penpal.api.tx.Assets.mint({
				id: RELAY_TOKEN,
				beneficiary: Enum("Id", alice.address),
				amount: 2_000n * WND,
			}),
			alice,
			penpal
		),
	]);
	// Given: Asset Hub accepts teleports of what was teleported away before.
	await mustSucceed(toRelay(alice, 2_000n * WND), alice);
	await setLimits([
		// So high and slow that they only count.
		{ lane: WITHDRAW, windows: [{ cap: 10n ** 9n * WND, window: 10 ** 9 }], mode: Leaky },
		{ lane: DEPOSIT, windows: [{ cap: 10n ** 9n * WND, window: 10 ** 9 }], mode: Leaky },
		{ lane: RELEASE_TO_PENPAL, windows: [{ cap: 100n * WND, window: 14_400 }], mode: breaker(90) },
	]);
}, 400_000);

afterAll(disconnect);

test("every way a program can move the native token is counted", async () => {
	const to = accountLocation(bob);
	const [ten, fee] = [wnd(10n * WND), wnd(WND)];
	const buy = Enum("BuyExecution", { fees: fee, weight_limit: Enum("Unlimited") });

	// What each program takes out of accounts here and puts into them, in WND.
	const programs: [string, any[], bigint, bigint][] = [
		[
			"withdraw and deposit",
			[Enum("WithdrawAsset", [ten]), Enum("DepositAsset", { assets: all, beneficiary: to })],
			10n,
			10n,
		],
		["transfer", [Enum("TransferAsset", { assets: [ten], beneficiary: to })], 10n, 10n],
		[
			"transfer to the reserves of another chain",
			[
				// The delivery fee is not in the holding here, so it is withdrawn when needed.
				Enum("SetFeesMode", { jit_withdraw: true }),
				Enum("TransferReserveAsset", { assets: [ten], dest: parachain(2000), xcm: [buy] }),
			],
			10n,
			10n,
		],
		[
			"deposit into the reserves of another chain",
			[
				Enum("WithdrawAsset", [ten]),
				Enum("DepositReserveAsset", { assets: all, dest: parachain(2000), xcm: [buy] }),
			],
			10n,
			10n,
		],
		[
			"teleport",
			[
				Enum("WithdrawAsset", [ten]),
				Enum("InitiateTeleport", {
					assets: all,
					dest: { parents: 1, interior: Enum("Here") },
					xcm: [
						Enum("BuyExecution", {
							fees: { id: { parents: 0, interior: Enum("Here") }, fun: Enum("Fungible", WND) },
							weight_limit: Enum("Unlimited"),
						}),
					],
				}),
			],
			10n,
			0n,
		],
		// Into the trap account, which is never refused and not counted, since a refusal would burn it.
		["leave behind", [Enum("WithdrawAsset", [ten])], 10n, 0n],
		[
			"claim what was left behind",
			[
				Enum("ClaimAsset", { assets: [ten], ticket: { parents: 0, interior: Enum("Here") } }),
				Enum("DepositAsset", { assets: all, beneficiary: to }),
			],
			10n,
			10n,
		],
	];

	const seen: [string, bigint, bigint][] = [];
	for (const [name, instructions] of programs) {
		const before = await Promise.all([noted(WITHDRAW), noted(DEPOSIT)]);
		const { ok, error } = await submit(execute(instructions), alice);
		if (!ok) throw new Error(`${name}: ${error}`);
		const after = await Promise.all([noted(WITHDRAW), noted(DEPOSIT)]);
		// Delivery fees are less than half a WND, and are counted as withdrawn when they are not
		// taken from what the program holds.
		const round = (v: bigint) => (v + WND / 2n) / WND;
		seen.push([name, round(after[0] - before[0]), round(after[1] - before[1])]);
	}
	expect(seen).toEqual(programs.map(([name, , out, into]) => [name, out, into]));
}, 300_000);

/** Two ways around the lanes that are known, and listed in the docs of `FlowLimitedTransactor`. */
test("known gaps: what XCM can move without being counted", async () => {
	const start = await Promise.all([noted(WITHDRAW), noted(RELEASE_TO_PENPAL)]);

	// When: Penpal sends a call that its account here dispatches, an ordinary transfer.
	const to = fresh("transact");
	const transfer = api.tx.Balances.transfer_allow_death({
		dest: Enum("Id", to.address),
		value: 100n * WND,
	});
	const send = penpal.api.tx.PolkadotXcm.send({
		dest: V5(parachain(1000)),
		message: V5([
			Enum("WithdrawAsset", [wnd(WND)]),
			Enum("BuyExecution", { fees: wnd(WND), weight_limit: Enum("Unlimited") }),
			Enum("Transact", {
				origin_kind: Enum("SovereignAccount"),
				fallback_max_weight: undefined,
				call: await transfer.getEncodedData(),
			}),
		]),
	});
	await mustSucceed(penpal.api.tx.Sudo.sudo({ call: send.decodedCall }), alice, penpal);
	await arrives(to, 99n * WND);

	// Then: only the fee is counted, and not the 100 that left Penpal's reserves.
	const afterTransact = await Promise.all([noted(WITHDRAW), noted(RELEASE_TO_PENPAL)]);
	expect(afterTransact.map((n, i) => (n - start[i]!) / WND)).toEqual([1n, 1n]);

	// When: a program swaps an asset that is not limited for WND, and deposits that.
	const { Assets, AssetConversion } = api.tx;
	const usdt = {
		parents: 0,
		interior: Enum("X2", [
			Enum("PalletInstance", 50),
			Enum("GeneralIndex", BigInt(3_000_000 + run)),
		]),
	};
	const id = Enum("Id", alice.address);
	const setup = [
		Assets.create({ id: 3_000_000 + run, admin: id, min_balance: 1n }),
		Assets.mint({ id: 3_000_000 + run, beneficiary: id, amount: 10n ** 12n }),
		AssetConversion.create_pool({ asset1: RELAY_TOKEN, asset2: usdt }),
		AssetConversion.add_liquidity({
			asset1: RELAY_TOKEN,
			asset2: usdt,
			amount1_desired: 1_000n * WND,
			amount2_desired: 10n ** 10n,
			amount1_min: 1n,
			amount2_min: 1n,
			mint_to: alice.address,
		}),
	];
	await mustSucceed(api.tx.Utility.batch_all({ calls: setup.map((c) => c.decodedCall) }), alice);
	const swapper = fresh("swapper");
	const swap = execute([
		Enum("WithdrawAsset", [{ id: usdt, fun: Enum("Fungible", 10n ** 9n) }]),
		Enum("ExchangeAsset", { give: all, want: [wnd(50n * WND)], maximal: true }),
		Enum("DepositAsset", { assets: all, beneficiary: accountLocation(swapper) }),
	]);
	await mustSucceed(swap, alice);

	// Then: WND left the account of the pool, and is not counted as withdrawn.
	expect(await free(assetHub, swapper.address)).toBeGreaterThan(50n * WND);
	expect(await noted(WITHDRAW)).toBe(afterTransact[0]!);
}, 400_000);

test("transfers from another chain over the limit are kept, and arrive after a reset", async () => {
	await reset(RELEASE_TO_PENPAL);
	const before = await parked(Penpal);
	const [first, second] = [fresh("first"), fresh("second")];

	// Given: 60 of the 100 that Penpal's reserves can release.
	await fromPenpal(first, 60n * WND);
	await arrives(first, 59n * WND);

	// When: 60 more.
	await fromPenpal(second, 60n * WND);
	const [large] = await newlyParked(Penpal, before, 1);

	// Then: the lane is tripped, although nothing more left the reserves.
	expect(await tripped(RELEASE_TO_PENPAL)).toBeTrue();
	expect((await used(RELEASE_TO_PENPAL))[0]!).toBeLessThanOrEqual(60n * WND);

	// Then: while it is, small transfers are kept too, however many. 20 of them once were enough for
	// anyone to remove the first one from the message queue for good.
	const small = Array.from({ length: 20 }, (_, i) => fresh(`small-${i}`));
	await submitAll(
		small.map((to) => fromPenpalTx(to, 2n * WND)),
		alice,
		penpal
	);
	const kept = await newlyParked(Penpal, before, 21);
	expect(kept[0]).toBe(large!);
	const queue = await api.query.MessageQueue.BookStateFor.getValue(Penpal, { at: "finalized" });
	expect(queue.message_count).toBe(0n);

	// Then: transfers of other chains are not affected.
	const other = fresh("other");
	await fromRelay(other, 5n * WND);
	await arrives(other, 4n * WND);

	// Then: only the reset origin can release them.
	expect((await submit(release(Penpal), bob)).error).toBe("BadOrigin");

	// When: the lane is reset, and all are released.
	await resetAndRelease(RELEASE_TO_PENPAL, Penpal);

	// Then: they arrive in full, less the fees of execution, as far as the cap allows: 60 and 14
	// times 2 fill it to 88, and one more to 90%, which trips it again.
	await arrives(second, 59n * WND);
	const again = await newlyParked(Penpal, [...before, ...kept], 1);
	const received = await Promise.all(small.map((to) => free(assetHub, to.address)));
	expect(received.filter((amount) => amount > WND).length + again.length).toBe(20);

	// When: the rest is released after another reset.
	await resetAndRelease(RELEASE_TO_PENPAL, Penpal);

	// Then: nothing is left, and everyone has their transfer.
	await Promise.all(small.map((to) => arrives(to, WND)));
	expect(await parked(Penpal)).toEqual(before);
}, 900_000);

test("a leaky lane needs no reset, only for capacity to come back", async () => {
	// Given: at most 50 WND into accounts here, back in 20 relay chain blocks.
	await setLimits([{ lane: DEPOSIT, windows: [{ cap: 50n * WND, window: 20 }], mode: Leaky }]);
	const before = await parked(Relay);
	const [first, second] = [fresh("leaky-1"), fresh("leaky-2")];

	// When: two teleports of 40.
	await fromRelay(first, 40n * WND);
	await fromRelay(second, 40n * WND);
	await newlyParked(Relay, before, 1);

	// Then
	expect(await tripped(DEPOSIT)).toBeFalse();
	await until("capacity to come back", async () => (await used(DEPOSIT))[0]! <= 5n * WND);
	await asRoot([release(Relay)]);
	await arrives(first, 39n * WND);
	await arrives(second, 39n * WND);
}, 600_000);

test("a local transfer over the limit fails, and trips the lane for everyone", async () => {
	// Given
	await setLimits([
		{ lane: WITHDRAW, windows: [{ cap: 100n * WND, window: 14_400 }], mode: breaker(100) },
		{ lane: DEPOSIT, windows: [{ cap: 10n ** 9n * WND, window: 10 ** 9 }], mode: Leaky },
	]);
	const before = await free(assetHub, alice.address);

	// When
	const refused = await submit(toRelay(bob, 150n * WND), alice);

	// Then: only the fee is gone.
	expect(refused.ok).toBeFalse();
	expect(eventsOf(refused, "FlowLimiter")).toEqual(["Tripped"]);
	expect(before - (await free(assetHub, alice.address))).toBeLessThan(WND);
	expect((await submit(toRelay(bob, WND), bob)).ok).toBeFalse();

	// Then: transfers that are not XCM still work.
	await mustSucceed(
		api.tx.Balances.transfer_allow_death({ dest: Enum("Id", bob.address), value: WND }),
		alice
	);

	// When
	await reset(WITHDRAW);

	// Then
	await mustSucceed(toRelay(bob, 10n * WND), bob);
}, 600_000);

/**
 * A refusal in a hook is kept in memory and picked up by nobody. A collator that imports a block
 * still has it in memory when it gets to the extrinsics, and the author did not.
 */
test("a refusal in a hook is ignored, and does not fork the chain", async () => {
	await setLimits([
		{ lane: WITHDRAW, windows: [{ cap: 100n * WND, window: 14_400 }], mode: breaker(100) },
	]);

	// Given: a program over the limit, for each of the next blocks, dispatched by the scheduler.
	const over = await execute([
		Enum("WithdrawAsset", [wnd(150n * WND)]),
		Enum("DepositAsset", { assets: all, beneficiary: accountLocation(bob) }),
	]);
	const asAlice = api.tx.Utility.dispatch_as({
		as_origin: Enum("system", Enum("Signed", alice.address)),
		call: over.decodedCall,
	});
	await asRoot([
		api.tx.Scheduler.schedule_after({
			after: 1,
			maybe_periodic: [1, 20],
			priority: 0,
			call: asAlice.decodedCall,
		}),
	]);

	// When: there are extrinsics in the blocks that follow, one every 2 seconds.
	const { nonce } = await api.query.System.Account.getValue(bob.address, { at: "best" });
	const remark = api.tx.System.remark({ remark: new Uint8Array() });
	const included = await Promise.all(
		Array.from({ length: 10 }, async (_, i) => {
			await sleep(2_000 * i);
			return submit(remark, bob, assetHub, { nonce: nonce + i });
		})
	);
	const dispatched = await Promise.all(
		included.map(async ({ block }) => {
			const events: any[] = await api.query.System.Events.getValue({ at: block.hash });
			return events.find(({ event }) => event.type === "Utility" && event.value.type === "DispatchedAs");
		})
	);

	// Then: some are in the same block as a refusal. It tripped nothing, and both collators agree on
	// the block, since it is finalized.
	const refused = dispatched.filter((d) => d && !d.event.value.value.result.success);
	expect(refused.length).toBeGreaterThan(0);
	expect(await tripped(WITHDRAW)).toBeFalse();
}, 600_000);
