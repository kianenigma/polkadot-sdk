import { test, expect } from "bun:test";
import { Presets } from "../src";
import { runPresetUntilLaunched, spawnMiner } from "../src/cmd";
import { Chain, EventOutcome, Observe, runTest, TestCase } from "../src/test-case";
import {
	alice,
	derivePubkeyFrom,
	getApis,
	GlobalTimeout,
	logger,
	nullifyUnsigned,
} from "../src/utils";

// A false claim at the top of the queue does not keep an honest solution below it from being
// verified: the signed validation phase is long enough to verify every entry of the queue.
//
// Alice registers a claim no solution can back, and submits no pages. Bob's miner submits an
// honest solution with a lower score. Alice's entry is verified first and slashed, then Bob's
// solution is verified and queued in the same signed validation phase.
const PRESET: Presets = Presets.FakeDev;
const PAGES = 4;
const MAX = 2n ** 127n;

test(
	`false signed leader is slashed and the next solution is queued on ${PRESET}`,
	async () => {
		const { killZn, paraLog } = await runPresetUntilLaunched(PRESET);
		const apis = await getApis();
		// Bob submits even though Alice's claim is higher.
		const killMiner = await spawnMiner(["--submission-strategy", "always"]);
		const aliceAccount = derivePubkeyFrom("//Alice");
		const bobAccount = derivePubkeyFrom("//Bob");

		const testCase = new TestCase(
			[
				Observe.on(Chain.Parachain, "Staking", "SessionRotated")
					.withDataCheck((x: any) => x.active_era == 0 && x.planned_era == 1)
					.onPass(() => {
						nullifyUnsigned(apis.paraApi).then((ok) => {
							logger.verbose("Nullified unsigned phase:", ok);
						});
					}),
				// once the signed phase opens, Alice registers a false claim.
				Observe.on(Chain.Parachain, "MultiBlockElection", "PhaseTransitioned")
					.withDataCheck((x: any) => x.to.type === "Signed")
					.onPass(() => {
						apis.paraApi.tx.MultiBlockElectionSigned.register({
							claimed_score: {
								minimal_stake: MAX,
								sum_stake: MAX,
								sum_stake_squared: 0n,
							},
						})
							.signAndSubmit(alice)
							.then((r) => logger.verbose("Alice registered:", r.ok));
					}),
				Observe.on(Chain.Parachain, "MultiBlockElectionSigned", "Registered").withDataCheck(
					(x: any) => x[1] === aliceAccount,
				),
				// Alice's entry is verified first, and slashed ...
				Observe.on(Chain.Parachain, "MultiBlockElectionSigned", "Slashed").withDataCheck(
					(x: any) => x[1] === aliceAccount,
				),
				// ... then all pages of Bob's solution are verified ...
				...Array.from({ length: PAGES }, () =>
					Observe.on(Chain.Parachain, "MultiBlockElectionVerifier", "Verified"),
				),
				// ... and it is queued, and Bob is rewarded.
				Observe.on(Chain.Parachain, "MultiBlockElectionVerifier", "Queued"),
				Observe.on(Chain.Parachain, "MultiBlockElectionSigned", "Rewarded").withDataCheck(
					(x: any) => x[1] === bobAccount,
				),
				Observe.on(
					Chain.Parachain,
					"MultiBlockElection",
					"PhaseTransitioned",
				).withDataCheck((x: any) => x.to.type === "Done"),
			].map((s) => s.build()),
			// strict order: Alice's pages are verified (and fail) before Bob's.
			false,
			() => {
				killMiner();
				killZn();
			},
		);

		const outcome = await runTest(testCase, apis, paraLog);
		expect(outcome).toEqual(EventOutcome.Done);
	},
	{ timeout: GlobalTimeout },
);
