import { describe, expect, test } from "bun:test";
import {
	auditCargoConfigContent,
	auditCargoTomlContent,
	auditRustSource,
	extractRustcWrappers,
} from "./rust-hygiene.ts";

describe("rust-hygiene static audit", () => {
	test("flags undocumented unsafe blocks and accepts preceding // SAFETY: comments", () => {
		const src = `
pub fn bad() {
    unsafe { std::hint::unreachable_unchecked(); }
}

pub fn good() {
    // SAFETY: invariant documented on preceding line.
    unsafe {
        let _ = 1;
    }
}
`;
		const findings = auditRustSource(src, "core/native/crates/zn-base/src/demo.rs");
		const unsafeHits = findings.filter((f) => f.rule === "UNDOCUMENTED_UNSAFE");
		expect(unsafeHits).toHaveLength(1);
		expect(unsafeHits[0]!.line).toBe(3);
	});

	test("exempts #[cfg(test)] blocks even when raw strings contain unbalanced braces", () => {
		const src = `
pub fn prod_ok() -> usize { 1 }

#[cfg(test)]
mod tests {
    #[test]
    fn handles_raw_braces() {
        let s = r#"{{{ not real code }"#;
        let _ = s.parse::<i32>().unwrap();
        panic!("allowed in tests");
    }
}
`;
		const findings = auditRustSource(src, "gpui-rs/crates/zn-ui-state/src/demo.rs");
		expect(findings.filter((f) => f.rule === "PROD_UNWRAP" || f.rule === "PROD_PANIC_MACRO")).toHaveLength(0);
	});

	test("flags dbg!(), todo!(), prod unwrap/panic, silent I/O drops, and allow without reason", () => {
		const src = `
#[allow(dead_code)]
pub fn noisy(x: Option<i32>) -> i32 {
    dbg!(x);
    let _ = std::fs::remove_file("tmp");
    x.unwrap()
}

#[allow(dead_code, reason = "kept for FFI symmetry")]
pub fn documented_allow() {}
`;
		const findings = auditRustSource(src, "core/native/crates/zn-io/src/demo.rs");
		const rules = findings.map((f) => f.rule);
		expect(rules).toContain("ALLOW_WITHOUT_REASON");
		expect(rules).toContain("DBG_OR_TODO");
		expect(rules).toContain("SILENT_ERROR_DROP");
		expect(rules).toContain("PROD_UNWRAP");
		expect(findings.filter((f) => f.rule === "ALLOW_WITHOUT_REASON")).toHaveLength(1);
	});

	test("flags opening data/library.sqlite in test modules without false-positiving on guard assertions", () => {
		const src = `
#[cfg(test)]
mod tests {
    #[test]
    fn oops() {
        let _ = RusqliteBackend::open_library("data/library.sqlite");
    }
    #[test]
    fn guard_msg_ok() {
        assert_ne!(p, "data/library.sqlite", "must never point at data/library.sqlite");
    }
}
`;
		const findings = auditRustSource(src, "core/native/crates/zn-db/src/demo.rs");
		const hits = findings.filter((f) => f.rule === "DATA_LIBRARY_SQLITE" && f.severity === "error");
		expect(hits).toHaveLength(1);
		expect(hits[0]!.line).toBe(6);
	});

	test("flags committed rustc-wrapper in repo .cargo/config.toml and ignores comments", () => {
		const cfg = `
# rustc-wrapper = "kache"
[build]
rustc-wrapper = "kache"
`;
		expect(extractRustcWrappers(cfg)).toEqual(["kache"]);
		const findings = auditCargoConfigContent(cfg, "gpui-rs/.cargo/config.toml");
		expect(findings).toHaveLength(1);
		expect(findings[0]!.rule).toBe("COMMITTED_RUSTC_WRAPPER");
		expect(findings[0]!.severity).toBe("error");
	});

	test("flags tokio full features in library Cargo.toml", () => {
		const toml = `
[dependencies]
tokio = { version = "1", features = ["full"] }
`;
		expect(auditCargoTomlContent(toml, "core/native/crates/zn-sync/Cargo.toml", true)).toHaveLength(1);
		expect(auditCargoTomlContent(toml, "gpui-rs/crates/zn-gpui-app/Cargo.toml", false)).toHaveLength(0);
	});
});
