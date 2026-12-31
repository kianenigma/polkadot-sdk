// Turns decoded chain values into text, for any lane of any runtime.

/** An XCM location as a path, e.g. `../Parachain(2000)/GeneralIndex(1)`. */
function location({ parents, interior }: any): string {
	const junctions = interior.type === "Here" ? [] : [interior.value].flat();
	if (!junctions.length) return ["here", "parent chain"][parents] ?? `${parents} levels up`;
	return [...Array(parents).fill(".."), ...junctions.map(value)].join("/");
}

/** Any decoded value on one line. */
export function value(v: any): string {
	if (v === undefined || v === null) return "";
	if (typeof v !== "object") return `${v}`;
	if ("parents" in v && "interior" in v) return location(v);
	if (Array.isArray(v)) return `[${v.map(value).join(", ")}]`;
	if ("type" in v) {
		const inner = value(v.value);
		return inner ? `${v.type}(${inner})` : v.type;
	}
	return Object.entries(v)
		.filter(([, field]) => field !== undefined)
		.map(([name, field]) => `${name} ${value(field)}`)
		.join(", ");
}

export type Lane = { type: string; value: { type: string; value?: any } };

/** What identifies a lane across blocks. */
export const laneKey = (lane: Lane) => value(lane);

/** The asset that flows through a lane, if the lane says so. */
export function assetOf({ value: { value: inner } }: Lane): any | undefined {
	const isLocation = (v: any) => v && typeof v === "object" && "parents" in v;
	return isLocation(inner) ? inner : isLocation(inner?.asset) ? inner.asset : undefined;
}

/** What a lane is about, besides its asset. */
export function detailOf(lane: Lane): string {
	const inner = lane.value.value;
	const asset = assetOf(lane);
	if (!asset) return value(inner);
	return asset === inner ? "" : value({ ...inner, asset: undefined });
}

/** `amount` in whole tokens, with at most two decimals, or more if it would otherwise be zero. */
export function amount(amount: bigint, decimals: number): string {
	const tokens = Number(amount) / 10 ** decimals;
	const digits = tokens !== 0 && Math.abs(tokens) < 0.01 ? { maximumSignificantDigits: 2 } : { maximumFractionDigits: 2 };
	return tokens.toLocaleString("en", digits);
}
