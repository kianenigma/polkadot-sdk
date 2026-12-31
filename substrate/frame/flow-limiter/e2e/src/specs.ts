// Writes the chain specs of `network.toml` to `.network`, from the runtimes in `WBUILD`.
//
// Build them with:
//   cargo build --release -p westend-runtime -p asset-hub-westend-runtime -p penpal-runtime \
//     --features westend-runtime/fast-runtime,asset-hub-westend-runtime/fast-runtime

import { $ } from "bun";
import { join } from "path";

const root = join(import.meta.dir, "..");
const wbuild = process.env.WBUILD ?? join(root, "../../../../target/release/wbuild");
const out = join(root, ".network");

async function spec(name: string, runtime: string, extra: string[], edit?: (patch: any) => void) {
	const wasm = join(wbuild, runtime, `${runtime.replaceAll("-", "_")}.compact.compressed.wasm`);
	const path = join(out, `${name}.json`);
	await $`chain-spec-builder -c ${path} create -t local -n ${name} -i ${name} -r ${wasm} ${extra} named-preset local_testnet`.quiet();
	const json = await Bun.file(path).json();
	json.properties = { tokenDecimals: 12, tokenSymbol: "WND" };
	edit?.(json.genesis.runtimeGenesis.patch);
	await Bun.write(path, JSON.stringify(json, null, 2));
	console.log(`wrote ${path}`);
}

const para = (id: number) => ["--relay-chain", "westend-local", "--para-id", `${id}`];

await $`mkdir -p ${out}`;
await Promise.all([
	spec("relay", "westend-runtime", []),
	spec("asset-hub", "asset-hub-westend-runtime", para(1000), (patch) => {
		// 26k generated stakers, which only slow down the start.
		delete patch.staking.devStakers;
	}),
	spec("penpal", "penpal-runtime", para(2000)),
]);
