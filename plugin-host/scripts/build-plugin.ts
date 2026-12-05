#!/usr/bin/env bun
// Moved to tools/plugin-kit/scripts/build-plugin.ts; this file keeps `bun plugin-host/scripts/build-plugin.ts` and its imports working.
import { main } from "../../tools/plugin-kit/scripts/build-plugin";
export * from "../../tools/plugin-kit/scripts/build-plugin";

if (import.meta.main) process.exit(await main(process.argv.slice(2)));
