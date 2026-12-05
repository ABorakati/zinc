// The Word add-ins never load the native core addon: the sidebar bundle always ran against a stub of this module, and no add-in
// code selects the native citation backend. This is that stub as a real module, so the shared code has no dependency on core/src.
// (core/src/native.ts is the full addon loader.)

export interface NativeCiteAddon {
	hayagrivaFormatDocJson?(reqJson: string): string;
}

export function nativeSlice(_slice: "CITE"): NativeCiteAddon | null {
	return null;
}

/** Parse `__ZN_HTTP__:<status>:<message>` errors thrown across N-API back into `{ status, message }`. */
export function parseNativeHttpError(err: unknown): { status: number; message: string } | null {
	const msg = err instanceof Error ? err.message : String(err);
	const m = /^__ZN_HTTP__:(\d{3}):([\s\S]*)$/.exec(msg);
	if (!m) return null;
	return { status: Number(m[1]), message: m[2]! };
}
