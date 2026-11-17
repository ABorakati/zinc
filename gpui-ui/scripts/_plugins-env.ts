// Imported FIRST by scripts/shot-plugins.tsx (before _shell-env and anything that creates the store): points the in-process core at the
// test library copy (os.tmpdir()/zn-plugins/library.sqlite, never the user's library) on TEST_CORE_PORT, and starts it, so every request
// the store makes waits for it instead of going to an external core.
import { existsSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { startCore } from "../src/core";
import { TEST_CORE_PORT, WORK_DIR_NAME } from "../src/plugins/contract";

export const WORK = join(tmpdir(), WORK_DIR_NAME);
export const LIBRARY = join(WORK, "library.sqlite");
if (!existsSync(LIBRARY)) throw new Error(`no test library at ${LIBRARY} (copy a library COPY there first)`);
process.env.ZN_DB = LIBRARY;
process.env.ZN_PORT = String(TEST_CORE_PORT); // taken: startCore falls back to a free port (never 23119/23120)
delete process.env.ZN_SERVICES; // no sync, no Zotero port
process.env.ZN_SHOTS ??= join(WORK, "shots");
mkdirSync(process.env.ZN_SHOTS, { recursive: true });

export const core = startCore();
