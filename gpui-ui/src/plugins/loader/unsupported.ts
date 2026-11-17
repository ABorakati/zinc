// A stand-in for a Mozilla API Zinc does not provide. Property reads work (so destructuring and feature checks do not crash at load)
// and calling or constructing it throws a clear error naming the API, which lands in the plugin's log.
export function unsupported(name: string, onUse?: (name: string) => void): any {
	const fail = (): never => {
		onUse?.(name);
		throw new Error(`${name} is not supported in Zinc`);
	};
	return new Proxy(function () {}, {
		apply: fail,
		construct: fail,
		get(_t, prop) {
			if (typeof prop === "symbol" || prop === "then" || prop === "toJSON") return undefined;
			return unsupported(`${name}.${prop}`, onUse);
		},
	});
}
