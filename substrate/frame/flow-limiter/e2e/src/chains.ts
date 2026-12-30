// Connections to the chains of `network.toml`, and the few things the tests do with them.
//
// The untyped papi API is used throughout, so that no types have to be generated from a running
// chain first. It encodes and decodes with the metadata of the chain.

import { createClient, Enum, type PolkadotClient } from "polkadot-api";
import { getTxCreator, type SignerTxCreator } from "polkadot-api/tx-creator";
import { getWsProvider } from "polkadot-api/ws";
import { sr25519CreateDerive } from "@polkadot-labs/hdkd";
import { DEV_MINI_SECRET, ss58Address } from "@polkadot-labs/hdkd-helpers";

export const WND = 10n ** 12n;

export type Chain = { name: string; client: PolkadotClient; api: any };

const connect = (name: string, port: number): Chain => {
	const client = createClient(getWsProvider(`ws://127.0.0.1:${port}`));
	return { name, client, api: client.getUnsafeApi() };
};

export const relay = connect("relay", 9944);
export const assetHub = connect("asset-hub", 9946);
export const penpal = connect("penpal", 9948);

// Accounts

export type Account = { address: string; publicKey: `0x${string}`; signer: SignerTxCreator };

const derive = sr25519CreateDerive(DEV_MINI_SECRET);

export function account(path: string): Account {
	const { publicKey, sign } = derive(path);
	return {
		address: ss58Address(publicKey),
		publicKey: `0x${Buffer.from(publicKey).toString("hex")}`,
		signer: getTxCreator(publicKey, "Sr25519", sign),
	};
}

export const alice = account("//Alice");
export const bob = account("//Bob");
export const charlie = account("//Charlie");

// Transactions

export type Included = {
	ok: boolean;
	/** `Pallet.Error` of a failed extrinsic. */
	error?: string;
	events: { pallet: string; name: string; data: any }[];
	block: { hash: string; number: number; index: number };
};

function errorName(error: any): string {
	const { type: pallet, value: name } = error?.value ?? {};
	// A failed XCM execution says in which instruction, and why.
	const detail = name?.value?.error ? ` (${name.value.index}: ${name.value.error.type})` : "";
	return pallet && name?.type ? `${pallet}.${name.type}${detail}` : `${error?.type}`;
}

/**
 * Submit `tx` to `chain`, and wait until it is in a finalized block. Everything here only looks at
 * finalized blocks: the collators replace the last ones now and then, and an extrinsic can end up
 * in another block, before or after others, with another result.
 */
export async function submit(
	tx: any,
	who: Account,
	chain = assetHub,
	options: { nonce?: number } = {}
): Promise<Included> {
	// Not papi's own tracking: that broadcasts 16 transactions at a time, and drops more silently.
	// Immortal, since a mortal one is born in a best block that the node may drop again.
	const all = { at: "best", mortality: { mortal: false }, ...options };
	const extrinsic = Buffer.from(await tx.create(who.signer, all)).toString("hex");
	let next = await finalizedNumber(chain);
	await chain.client._request("author_submitExtrinsic", [`0x${extrinsic}`]);

	return until("an extrinsic to be finalized", async () => {
		for (const last = await finalizedNumber(chain); next <= last; next++) {
			const included = (await blockAt(chain, next)).get(extrinsic);
			if (included) return included;
		}
		return false;
	});
}

const finalizedNumber = async (chain: Chain) => (await chain.client.getFinalizedBlock()).number;

/** The extrinsics of a block, by their bytes. Kept, since many transactions look for theirs. */
async function blockAt(chain: Chain, number: number): Promise<Map<string, Included>> {
	const hash = await chain.client._request<string>("chain_getBlockHash", [number]);
	const key = `${chain.name} ${hash}`;
	if (!blocks.has(key)) blocks.set(key, readBlock(chain, number, hash));
	return blocks.get(key)!;
}
const blocks = new Map<string, Promise<Map<string, Included>>>();

async function readBlock(chain: Chain, number: number, hash: string) {
	const [{ block }, records] = await Promise.all([
		chain.client._request<any>("chain_getBlock", [hash]),
		chain.api.query.System.Events.getValue({ at: hash }) as Promise<any[]>,
	]);
	return new Map<string, Included>(
		block.extrinsics.map((extrinsic: string, index: number) => {
			const events = records
				.filter(({ phase }) => phase.type === "ApplyExtrinsic" && phase.value === index)
				.map(({ event: { type, value } }) => ({ pallet: type, name: value.type, data: value.value }));
			const failed = events.find((e) => e.pallet === "System" && e.name === "ExtrinsicFailed");
			return [
				extrinsic.slice(2),
				{
					ok: !failed,
					error: failed && errorName(failed.data.dispatch_error),
					events,
					block: { hash, number, index },
				},
			];
		})
	);
}

/** Like [`submit`], but the extrinsic must succeed. */
export async function mustSucceed(tx: any, who: Account, chain = assetHub): Promise<Included> {
	const included = await submit(tx, who, chain);
	if (!included.ok) throw new Error(`extrinsic failed: ${included.error}`);
	return included;
}

/** Submit all `txs` of one account at once, with consecutive nonces. */
export async function submitAll(
	txs: any[],
	who: Account,
	chain = assetHub
): Promise<Included[]> {
	const { nonce } = await chain.api.query.System.Account.getValue(who.address, { at: "best" });
	return Promise.all(txs.map((tx, i) => submit(tx, who, chain, { nonce: nonce + i })));
}

export const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Wait until `check` returns something other than `undefined` or `false`. */
export async function until<T>(
	what: string,
	check: () => Promise<T | undefined | false>,
	timeout = 180_000
): Promise<T> {
	const end = Date.now() + timeout;
	while (Date.now() < end) {
		const result = await check();
		if (result !== undefined && result !== false) return result;
		await sleep(2_000);
	}
	throw new Error(`timed out waiting for: ${what}`);
}

/**
 * Open message channels between Asset Hub and Penpal, unless they are open already. Not part of the
 * genesis, because collators skip messages that the relay chain queued in its genesis block.
 */
export async function openChannels(): Promise<void> {
	const pairs = [
		[1000, 2000],
		[2000, 1000],
	] as const;
	const isOpen = async () => {
		const channels = await Promise.all(
			pairs.map(([sender, recipient]) =>
				relay.api.query.Hrmp.HrmpChannels.getValue({ sender, recipient }, { at: "finalized" })
			)
		);
		return channels.every(Boolean);
	};
	if (await isOpen()) return;
	const calls = pairs.map(
		([sender, recipient]) =>
			relay.api.tx.Hrmp.force_open_hrmp_channel({
				sender,
				recipient,
				max_capacity: 8,
				max_message_size: 8_192,
			}).decodedCall
	);
	const batch = relay.api.tx.Utility.batch_all({ calls });
	await mustSucceed(relay.api.tx.Sudo.sudo({ call: batch.decodedCall }), alice, relay);
	await until("the channels to open, in the next session", isOpen);
}

// XCM

export const Here = Enum("Here");
export const RELAY_TOKEN = { parents: 1, interior: Here };
export const parachain = (id: number) => ({
	parents: 1,
	interior: Enum("X1", Enum("Parachain", id)),
});
export const accountLocation = (who: Account) => ({
	parents: 0,
	interior: Enum("X1", Enum("AccountId32", { network: undefined, id: who.publicKey })),
});
/** The account on Asset Hub that belongs to another parachain. */
export function siblingAccount(id: number): string {
	const bytes = Buffer.alloc(32);
	bytes.write("sibl");
	bytes.writeUInt32LE(id, 4);
	return ss58Address(bytes);
}
export const wnd = (amount: bigint) => ({ id: RELAY_TOKEN, fun: Enum("Fungible", amount) });

/**
 * Dispatch `calls` on Asset Hub as root, all or none: the sudo account of the relay chain sends
 * them in a message. Resolves once they are dispatched.
 */
export async function asRoot(calls: any[]): Promise<void> {
	// The message also writes this, which tells when it was executed.
	const [key, marker] = ["e2e:root", `${Date.now()}`].map((text) => new TextEncoder().encode(text));
	const { System, Utility } = assetHub.api.tx;
	const batch = Utility.batch_all({
		calls: [...calls, System.set_storage({ items: [[key, marker]] })].map((c) => c.decodedCall),
	});
	const send = relay.api.tx.XcmPallet.send({
		dest: Enum("V5", { parents: 0, interior: Enum("X1", Enum("Parachain", 1000)) }),
		message: Enum("V5", [
			Enum("UnpaidExecution", {
				weight_limit: Enum("Unlimited"),
				check_origin: undefined,
			}),
			Enum("Transact", {
				origin_kind: Enum("Superuser"),
				fallback_max_weight: undefined,
				call: await batch.getEncodedData(),
			}),
		]),
	});
	const sudo = await mustSucceed(relay.api.tx.Sudo.sudo({ call: send.decodedCall }), alice, relay);
	const { sudo_result } = sudo.events.find((e) => e.name === "Sudid")!.data;
	if (!sudo_result.success) throw new Error(`sudo failed: ${errorName(sudo_result.value.error)}`);

	const hex = (bytes: Uint8Array) => `0x${Buffer.from(bytes).toString("hex")}`;
	await until("Asset Hub to dispatch what root sent", async () => {
		const { hash } = await assetHub.client.getFinalizedBlock();
		const found = await assetHub.client._request("state_getStorage", [hex(key!), hash]);
		return found === hex(marker!);
	});
}

// Flow limiter

export type Window = { cap: bigint; window: number };
export const Leaky = Enum("Leaky");
/** `percent` of the cap trips the lane. */
export const breaker = (percent: number) => Enum("Breaker", { trip_at: percent * 10_000_000 });

/** Set limits, with nothing in use, in one go. */
export async function setLimits(
	limits: { lane: any; windows: Window[]; mode: any }[]
): Promise<void> {
	const { FlowLimiter } = assetHub.api.tx;
	await asRoot(
		limits.flatMap(({ lane, windows, mode }) => [
			// Removed first, so that nothing is left from an earlier run.
			FlowLimiter.set_limit({ lane, limit: undefined }),
			FlowLimiter.set_limit({ lane, limit: { windows, mode } }),
		])
	);
}

export const reset = (lane: any) => asRoot([assetHub.api.tx.FlowLimiter.reset({ lane })]);

export type LaneState = {
	windows: { limit: Window; noted: bigint; since: number }[];
	mode: { type: string; value?: any };
	tripped: boolean;
};

export const laneState = (lane: any, at = "finalized"): Promise<LaneState | undefined> =>
	assetHub.api.query.FlowLimiter.Lanes.getValue(lane, { at });

/** The result of a view function, whether or not papi wraps it. */
export async function view(call: Promise<any>): Promise<any> {
	const result = await call;
	return result?.success === undefined ? result : result.value;
}

/** What is in use of each window of `lane` now. */
export async function used(lane: any, at = "finalized"): Promise<bigint[]> {
	const windows = await view(assetHub.api.view.FlowLimiter.used(lane, { at }));
	if (!windows) throw new Error("the lane has no limit");
	return windows;
}

/** The relay chain block number that limits count in, as of an Asset Hub block. */
export const relayBlockAt = async (hash: string): Promise<number> =>
	(await assetHub.api.query.ParachainSystem.ValidationData.getValue({ at: hash })).relay_parent_number;

export const free = async (chain: Chain, address: string): Promise<bigint> =>
	(await chain.api.query.System.Account.getValue(address, { at: "finalized" })).data.free;

// Parked messages

/** Where the messages of a chain come from, as Asset Hub sees it. */
export const Relay = Enum("Parent");
export const Penpal = Enum("Sibling", 2000);

/** The indices of the parked messages of a chain, oldest first. */
export async function parked(from: any): Promise<number[]> {
	const entries: any[] = await assetHub.api.query.FlowLimiter.Parked.getEntries(from, { at: "finalized" });
	return entries.map(({ keyArgs: [, index] }) => index).sort((a, b) => a - b);
}

/** Let all parked messages of a chain go back to the queue. */
export const release = (from: any) =>
	assetHub.api.tx.FlowLimiter.release({ message_origin: from });

/** Reset `lane`, let the parked messages of a chain go back, and wait until they have. */
export async function resetAndRelease(lane: any, from: any): Promise<void> {
	const released = await parked(from);
	await asRoot([assetHub.api.tx.FlowLimiter.reset({ lane }), release(from)]);
	await until("the messages to be back in the queue", async () => {
		const left = await parked(from);
		return released.every((index) => !left.includes(index));
	});
}

export const disconnect = () => [relay, assetHub, penpal].forEach(({ client }) => client.destroy());
