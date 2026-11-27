import { type NativeCoreAddon, nativeSlice } from "../native";

export type { NativeCoreAddon };

/** Returns the native zn_core addon for IO unless disabled via ZN_NATIVE=0 or ZN_NATIVE_IO=0. */
export function nativeIo(): NativeCoreAddon | null {
	return nativeSlice("IO");
}
