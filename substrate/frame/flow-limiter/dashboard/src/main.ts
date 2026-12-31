// Shows how much of every flow limit is in use, on any chain with `pallet-flow-limiter`.
//
// Only uses the chain's own metadata: the limits come from the pallet's storage, and what is in use
// of them from its view function, so the pallet's math is not repeated here.

import { createClient, type PolkadotClient } from "polkadot-api";
import { getWsProvider } from "polkadot-api/ws";
import { amount, assetOf, detailOf, laneKey, value, type Lane } from "./format";

type Unit = { symbol: string; decimals: number };
type Row = {
	lane: Lane;
	state: { windows: { limit: { cap: bigint; window: number } }[]; mode: any; tripped: boolean };
	used: bigint[];
	unit: Unit;
};

const HISTORY = 100;
const $ = <T extends Element>(selector: string) => document.querySelector<T>(selector)!;
const escape = (text: string) =>
	text.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);

let client: PolkadotClient | undefined;
/** Per lane, how full its fullest window was in the last blocks. */
let history = new Map<string, { block: number; share: number }[]>();

// Reading the chain

/** Symbol and decimals of what flows through a lane, by asset. */
const units = new Map<string, Unit>();

/** Symbol and decimals of what flows through `lane`, found where Asset Hub keeps them. */
async function unitOf(api: any, native: Unit, lane: Lane, at: string): Promise<Unit> {
	const asset = assetOf(lane);
	if (!asset || asset.interior.type === "Here") return native;
	const known = units.get(value(asset));
	if (known) return known;
	const junctions = [asset.interior.value].flat();
	const isLocal = asset.parents === 0 && junctions.at(-1)?.type === "GeneralIndex";
	try {
		const metadata = isLocal
			? await api.query.Assets.Metadata.getValue(Number(junctions.at(-1).value), { at })
			: await api.query.ForeignAssets.Metadata.getValue(asset, { at });
		const symbol = new TextDecoder().decode(metadata.symbol);
		if (symbol) {
			units.set(value(asset), { symbol, decimals: metadata.decimals });
			return units.get(value(asset))!;
		}
	} catch {
		// The chain keeps its assets elsewhere.
	}
	return { symbol: "units", decimals: 0 };
}

async function readLanes(api: any, native: Unit, at: string): Promise<Row[]> {
	const entries: any[] = await api.query.FlowLimiter.Lanes.getEntries({ at });
	const rows = await Promise.all(
		entries.map(async ({ keyArgs: [lane], value: state }) => {
			const [result, unit] = await Promise.all([
				api.view.FlowLimiter.used(lane, { at }),
				unitOf(api, native, lane, at),
			]);
			return { lane, state, used: result?.value ?? result, unit };
		})
	);
	// A fixed order, so that rows do not move while someone reads them.
	return rows.sort((a, b) => laneKey(a.lane).localeCompare(laneKey(b.lane)));
}

/** How many messages of each chain went over a limit and wait to be released. */
async function readParked(api: any, at: string): Promise<[string, number][]> {
	const entries: any[] = await api.query.FlowLimiter.ParkedInfoOf.getEntries({ at });
	return entries
		.map(({ keyArgs: [from], value: { count } }): [string, number] => [value(from), count])
		.filter(([, count]) => count > 0);
}

/** What happened in a block that has to do with limits. */
async function readActivity(api: any, at: string): Promise<[string, string][]> {
	const events: any[] = await api.query.System.Events.getValue({ at });
	const activity = events.flatMap(({ event: { type: pallet, value: event }, phase }): [string, string][] => {
		if (pallet === "FlowLimiter") {
			const { lane, lanes, limit, message_origin, index, count } = event.value;
			const from = value(message_origin);
			const known: Record<string, [string, string]> = {
				Tripped: ["Lane tripped", value(lane)],
				Reset: ["Lane reset", value(lane)],
				LimitSet: [limit ? "Limit set" : "Limit removed", value(lane)],
				MessageParked: [
					"Message refused and kept",
					`Number ${index} from ${from}, by ${lanes?.map(value).join(" and ")}`,
				],
				MessagesReleased: ["Messages released", `${count} from ${from}`],
				MessageDiscarded: ["Message discarded", `Number ${index} from ${from}`],
			};
			return [known[event.type] ?? [event.type, value(event.value)]];
		}
		if (pallet === "System" && event.type === "ExtrinsicFailed") {
			const error = event.value.dispatch_error.value;
			if (error?.type !== "FlowLimiter") return [];
			const why = error.value.type === "Tripped" ? "lane is tripped" : "over the limit";
			return [[`Extrinsic refused, ${why}`, `Extrinsic ${phase.value}`]];
		}
		return [];
	});

	// Many in one block that only differ by their number are one row.
	const rows: [string, string][] = [];
	const split = (where: string) => where.match(/^(\D*)(\d+)(.*)$/)?.slice(1) ?? [where, "", ""];
	const merged = new Set<string>();
	for (const [what, where] of activity) {
		const [before, , after] = split(where);
		const same = activity.filter((other) => {
			const parts = split(other[1]);
			return other[0] === what && parts[0] === before && parts[2] === after;
		});
		const key = [what, before, after].join();
		if (same.length < 3) rows.push([what, where]);
		else if (!merged.has(key)) {
			merged.add(key);
			const numbers = same.map((other) => Number(split(other[1])[1]));
			const range = `${Math.min(...numbers)} to ${Math.max(...numbers)}`;
			rows.push([`${what}, ${same.length} times`, `${before}${range}${after}`]);
		}
	}
	return rows;
}

// Drawing

const ICONS = {
	open: `<svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><circle cx="7" cy="7" r="6" fill="var(--good)"/><path d="M4 7.2 6.2 9.4 10 5" fill="none" stroke="#fff" stroke-width="1.6"/></svg>`,
	filling: `<svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><path d="M7 1 13.5 12.5H.5Z" fill="var(--warning)"/><path d="M7 5v4M7 10v1.4" stroke="#191919" stroke-width="1.5"/></svg>`,
	tripped: `<svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><rect x="1" y="1" width="12" height="12" rx="2" fill="var(--critical)"/><path d="M4.4 4.4 9.6 9.6M9.6 4.4 4.4 9.6" stroke="#fff" stroke-width="1.6"/></svg>`,
};

const share = (used: bigint, cap: bigint) => (cap === 0n ? 1 : Number((used * 10_000n) / cap) / 10_000);

/** `trip_at` is in parts per billion. */
const tripAt = (mode: any): number | undefined =>
	mode.type === "Breaker" ? mode.value.trip_at / 1e9 : undefined;

function drawLane({ lane, state, used, unit }: Row): string {
	const shares = state.windows.map((w, i) => share(used[i]!, w.limit.cap));
	const fullest = Math.max(...shares);
	const trip = tripAt(state.mode);
	const status = state.tripped ? "tripped" : fullest >= 0.75 * (trip ?? 1) ? "filling" : "open";
	const says = {
		open: "Open",
		filling: "Nearly full",
		tripped: "Tripped, refuses everything until reset",
	}[status];
	const mode =
		trip === undefined
			? "Leaky: recovers on its own"
			: `Breaker: trips at ${Math.round(trip * 100)}% or on a refusal`;

	const windows = state.windows.map(({ limit }, i) => {
		const color = state.tripped ? "critical" : shares[i]! >= 0.75 * (trip ?? 1) ? "warning" : "flow";
		const empties = limit.cap === 0n ? 0 : Math.ceil(shares[i]! * limit.window);
		const label = `${amount(used[i]!, unit.decimals)} of ${amount(limit.cap, unit.decimals)} ${unit.symbol}`;
		return `<div class="window">
			<div class="figures"><span>${escape(label)}</span><span>${(shares[i]! * 100).toFixed(1)}%</span></div>
			<div class="meter" role="meter" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${Math.round(shares[i]! * 100)}"
				aria-label="${escape(label)}" style="--fill: var(--${color}); --track: var(--${color}-track)">
				<div class="fill" style="width: ${shares[i]! * 100}%"></div>
				${trip === undefined ? "" : `<div class="trip" style="left: calc(${trip * 100}% - 1px)"></div>`}
			</div>
			<p>Window of ${limit.window.toLocaleString("en")} blocks${empties ? `, empty in ${empties.toLocaleString("en")}` : ""}</p>
		</div>`;
	});

	const key = laneKey(lane);
	return `<article class="lane" data-state="${status}">
		<div>
			<h3><span>${escape(lane.type)} /</span> ${escape(lane.value.type)}</h3>
			<p title="${escape(value(lane.value.value))}">${escape([unit.symbol, detailOf(lane)].filter(Boolean).join(", "))}</p>
			<p class="state">${ICONS[status]} ${says}</p>
			<p>${mode}</p>
		</div>
		<div>${windows.join("")}</div>
		<div>${drawHistory(key)}</div>
	</article>`;
}

/** The fullest window over the last blocks, as an area from 0 to 100%. */
function drawHistory(key: string): string {
	const points = history.get(key) ?? [];
	if (points.length < 2) return "";
	const [W, H] = [220, 58];
	const first = points[0]!.block;
	const span = Math.max(points.at(-1)!.block - first, 1);
	const x = (block: number) => ((block - first) / span) * W;
	const y = (s: number) => H - 1 - Math.min(s, 1) * (H - 3);
	const line = points.map((p) => `${x(p.block).toFixed(1)},${y(p.share).toFixed(1)}`).join(" ");
	return `<svg class="history" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none" data-key="${escape(key)}"
			role="img" aria-label="Share of the fullest window in use, block ${first} to ${points.at(-1)!.block}">
			<line x1="0" x2="${W}" y1="${y(1)}" y2="${y(1)}" stroke="var(--line)" vector-effect="non-scaling-stroke"/>
			<line x1="0" x2="${W}" y1="${y(0)}" y2="${y(0)}" stroke="var(--line)" vector-effect="non-scaling-stroke"/>
			<polygon points="0,${y(0)} ${line} ${W},${y(0)}" fill="var(--flow-track)" opacity="0.6"/>
			<polyline points="${line}" fill="none" stroke="var(--flow)" stroke-width="2" stroke-linejoin="round" vector-effect="non-scaling-stroke"/>
		</svg>
		<p>In use, last ${points.length} blocks</p>`;
}

function draw(chain: string, block: number, rows: Row[], parked: [string, number][]) {
	for (const { lane, state, used } of rows) {
		const points = history.get(laneKey(lane)) ?? [];
		const fullest = Math.max(...state.windows.map((w, i) => share(used[i]!, w.limit.cap)));
		history.set(laneKey(lane), [...points, { block, share: fullest }].slice(-HISTORY));
	}
	const tripped = rows.filter((row) => row.state.tripped).length;
	const count = `${rows.length} ${rows.length === 1 ? "lane has" : "lanes have"} a limit`;
	$("#status").innerHTML = rows.length
		? `<strong>${escape(chain)}</strong>, block ${block.toLocaleString("en")}. ${count}, ${tripped || "none"} tripped.`
		: `<strong>${escape(chain)}</strong>, block ${block.toLocaleString("en")}. No lane has a limit yet. Set one with <code>FlowLimiter.set_limit</code>.`;
	$("#lanes").innerHTML = rows.map(drawLane).join("");
	$("#parked").innerHTML = parked.length
		? `Messages waiting to be released: ${parked
				.map(([from, count]) => `<strong>${count.toLocaleString("en")}</strong> from ${escape(from)}`)
				.join(", ")}`
		: "No messages are waiting to be released.";
}

function drawActivity(block: number, activity: [string, string][]) {
	if (!activity.length) return;
	$("#activity").removeAttribute("hidden");
	const rows = activity
		.map((cells) => `<tr>${[block.toLocaleString("en"), ...cells].map((c) => `<td>${escape(c)}</td>`).join("")}</tr>`)
		.reverse();
	const body = $("#activity tbody");
	body.insertAdjacentHTML("afterbegin", rows.join(""));
	while (body.children.length > 30) body.lastElementChild!.remove();
}

$("#lanes").addEventListener("pointermove", (event) => {
	const { clientX, clientY, target } = event as PointerEvent;
	const chart = (target as Element).closest<SVGElement>(".history");
	const tooltip = $<HTMLElement>("#tooltip");
	const points = chart && history.get(chart.dataset.key!);
	tooltip.hidden = !points;
	if (!chart || !points) return;
	const { left, width } = chart.getBoundingClientRect();
	const [first, last] = [points[0]!.block, points.at(-1)!.block];
	const block = first + ((clientX - left) / width) * (last - first);
	const near = points.reduce((a, b) => (Math.abs(b.block - block) < Math.abs(a.block - block) ? b : a));
	tooltip.textContent = `Block ${near.block.toLocaleString("en")}: ${(near.share * 100).toFixed(1)}% in use`;
	tooltip.style.left = `${Math.min(clientX + 12, innerWidth - 190)}px`;
	tooltip.style.top = `${clientY + 14}px`;
});
$("#lanes").addEventListener("pointerleave", () => ($<HTMLElement>("#tooltip").hidden = true));

// Connecting

async function connect(endpoint: string) {
	client?.destroy();
	history = new Map();
	units.clear();
	$("#lanes").innerHTML = "";
	$("#parked").innerHTML = "";
	$("#activity tbody").innerHTML = "";
	$("#activity").setAttribute("hidden", "");
	$("#status").textContent = `Connecting to ${endpoint}`;

	const current = (client = createClient(getWsProvider(endpoint)));
	const fail = (error: unknown) => {
		if (current === client) $("#status").textContent = `Could not read the limits: ${error}`;
	};
	try {
		const { name, properties } = await current.getChainSpecData();
		const native: Unit = {
			symbol: [properties?.tokenSymbol].flat()[0] ?? "units",
			decimals: [properties?.tokenDecimals].flat()[0] ?? 0,
		};
		const api: any = current.getUnsafeApi();
		await api.getStaticApis?.();

		let seen = 0;
		let reading = false;
		current.bestBlocks$.subscribe({
			next: async (blocks) => {
				// While a block is being read, later ones wait for the next notification.
				if (reading) return;
				reading = true;
				try {
					const fresh = blocks.filter((block) => block.number > seen).reverse();
					for (const { number, hash } of fresh) {
						const [rows, parked, activity] = await Promise.all([
							readLanes(api, native, hash),
							readParked(api, hash),
							readActivity(api, hash),
						]);
						if (current !== client) return;
						draw(name, number, rows, parked);
						if (seen) drawActivity(number, activity);
						seen = number;
					}
				} catch (error) {
					fail(error);
				} finally {
					reading = false;
				}
			},
			error: fail,
		});
	} catch (error) {
		fail(error);
	}
}

const fromUrl = new URLSearchParams(location.search).get("node");
$<HTMLInputElement>("#endpoint").value = fromUrl ?? "ws://127.0.0.1:9946";
$<HTMLFormElement>("#connect").addEventListener("submit", (event) => {
	event.preventDefault();
	connect($<HTMLInputElement>("#endpoint").value.trim());
});
connect($<HTMLInputElement>("#endpoint").value);
