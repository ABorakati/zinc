//! Always-on test plugin, encoded against the actual reader, lifecycle and UI WIT APIs.
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, CustomSection, DataSection, EntityType, ExportKind,
    ExportSection, Function, FunctionSection, GlobalSection, GlobalType, ImportSection,
    Instruction as I, MemorySection, MemoryType, Module, TypeSection, ValType,
};
use wit_component::{ComponentEncoder, StringEncoding, metadata};
use wit_parser::abi::{AbiVariant, WasmType};
use wit_parser::{Resolve, UnresolvedPackageGroup};

pub const PLUGIN_ID: &str = "reader-popup-probe@zinc.test";
pub const LISTENER: &str = "reader-popup-probe";

/// Generate a component that registers the real WIT popup listener on startup, renders a
/// button while mounted, changes it on press and rejects a duplicate mount until unmount.
pub fn component() -> Result<Vec<u8>, String> {
    let files = [
        include_str!("../../../../plugin-api/wit/types.wit"),
        include_str!("../../../../plugin-api/wit/lifecycle.wit"),
        include_str!("../../../../plugin-api/wit/ui.wit"),
        include_str!("../../../../plugin-api/wit/extend.wit"),
        include_str!("../../../../plugin-api/wit/reader.wit"),
    ];
    let mut wit = "package zinc:plugin@0.1.0;\n".to_owned();
    for source in files {
        for line in source
            .lines()
            .filter(|l| !l.trim_start().starts_with("package "))
        {
            wit.push_str(line);
            wit.push('\n');
        }
    }
    wit.push_str(
        "world mock-reader-popup { import reader; export lifecycle; export ui-events; }\n",
    );
    let mut resolve = Resolve::new();
    let group = UnresolvedPackageGroup::parse("mock-reader-popup.wit", &wit)
        .map_err(|e| format!("{e:?}"))?;
    let pkg = resolve.push_group(group).map_err(|e| format!("{e:#}"))?;
    let world = resolve
        .select_world(&[pkg], Some("mock-reader-popup"))
        .map_err(|e| format!("{e:#}"))?;
    let component_type = metadata::encode(&resolve, world, StringEncoding::UTF8, None, false)
        .map_err(|e| format!("{e:#}"))?;
    let abi_ty = |ty: &WasmType| match ty {
        WasmType::I32 | WasmType::Pointer | WasmType::Length => ValType::I32,
        WasmType::I64 | WasmType::PointerOrI64 => ValType::I64,
        WasmType::F32 => ValType::F32,
        WasmType::F64 => ValType::F64,
    };
    let reader = resolve.packages[pkg].interfaces["reader"];
    let register = &resolve.interfaces[reader].functions["register-listener"];
    let register_sig = resolve.wasm_signature(AbiVariant::GuestImport, register);
    assert_eq!(register_sig.params.len(), 9);
    assert!(register_sig.retptr && !register_sig.indirect_params);

    let mut types = TypeSection::new();
    types.ty().function(
        register_sig.params.iter().map(abi_ty),
        register_sig.results.iter().map(abi_ty),
    );
    types.ty().function([ValType::I32; 4], [ValType::I32]);
    let mut imports = ImportSection::new();
    imports.import(
        "zinc:plugin/reader@0.1.0",
        "register-listener",
        EntityType::Function(0),
    );
    let mut funcs = FunctionSection::new();
    funcs.function(1);
    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("cabi_realloc", ExportKind::Func, 1);
    let mut code = CodeSection::new();

    // Small bounded bump allocator: the mock only lowers a few short contexts.
    let mut realloc = Function::new([(1, ValType::I32)]);
    realloc.instruction(&I::GlobalGet(0));
    realloc.instruction(&I::LocalGet(2));
    realloc.instruction(&I::I32Const(1));
    realloc.instruction(&I::I32Sub);
    realloc.instruction(&I::I32Add);
    realloc.instruction(&I::LocalGet(2));
    realloc.instruction(&I::I32Const(1));
    realloc.instruction(&I::I32Sub);
    realloc.instruction(&I::I32Const(-1));
    realloc.instruction(&I::I32Xor);
    realloc.instruction(&I::I32And);
    realloc.instruction(&I::LocalTee(4));
    realloc.instruction(&I::LocalGet(3));
    realloc.instruction(&I::I32Add);
    realloc.instruction(&I::GlobalSet(0));
    realloc.instruction(&I::LocalGet(4));
    realloc.instruction(&I::End);
    code.function(&realloc);

    let mut index = 2;
    for iface in ["lifecycle", "ui-events"] {
        let id = resolve.packages[pkg].interfaces[iface];
        for (name, func) in &resolve.interfaces[id].functions {
            let sig = resolve.wasm_signature(AbiVariant::GuestExport, func);
            types.ty().function(
                sig.params.iter().map(abi_ty),
                sig.results.iter().map(abi_ty),
            );
            funcs.function(index);
            exports.export(
                &format!("zinc:plugin/{iface}@0.1.0#{name}"),
                ExportKind::Func,
                index,
            );
            let mut f = Function::new([]);
            if iface == "lifecycle" && name == "startup" {
                // Register twice for the same slot with different IDs. Only the later
                // registration may mount (one listener per plugin).
                for (ptr, len) in [(512, 3), (128, LISTENER.len() as i32)] {
                    for v in [ptr, len, 0, 1, 0, 0, 0, 0, 1024] {
                        f.instruction(&I::I32Const(v));
                    }
                    f.instruction(&I::Call(0));
                }
            }
            if iface == "ui-events" && name == "mount" {
                f.instruction(&I::GlobalGet(1));
                f.instruction(&I::If(BlockType::Result(ValType::I32)));
                f.instruction(&I::I32Const(3072)); // duplicate mount
                f.instruction(&I::Else);
                f.instruction(&I::I32Const(1));
                f.instruction(&I::GlobalSet(1));
                f.instruction(&I::I32Const(2048)); // first mount
                f.instruction(&I::End);
            } else if iface == "ui-events" && name == "unmount" {
                f.instruction(&I::I32Const(0));
                f.instruction(&I::GlobalSet(1));
            } else if iface == "ui-events" && name == "on-event" {
                f.instruction(&I::I32Const(4096));
            } else {
                for ty in &sig.results {
                    match abi_ty(ty) {
                        ValType::I32 => f.instruction(&I::I32Const(1024)),
                        ValType::I64 => f.instruction(&I::I64Const(0)),
                        ValType::F32 => f.instruction(&I::F32Const(0.0.into())),
                        ValType::F64 => f.instruction(&I::F64Const(0.0.into())),
                        _ => unreachable!(),
                    };
                }
            }
            f.instruction(&I::End);
            code.function(&f);
            index += 1;
        }
    }
    let mut memory = MemorySection::new();
    memory.memory(MemoryType {
        minimum: 16,
        maximum: Some(16),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    let mut globals = GlobalSection::new();
    let global = GlobalType {
        val_type: ValType::I32,
        mutable: true,
        shared: false,
    };
    globals.global(global, &ConstExpr::i32_const(32768));
    globals.global(global, &ConstExpr::i32_const(0));

    let mut data = DataSection::new();
    data.active(
        0,
        &ConstExpr::i32_const(128),
        LISTENER.as_bytes().iter().copied(),
    );
    data.active(0, &ConstExpr::i32_const(512), b"old".iter().copied());
    for (n, handler, label, rev) in [
        (2048, "probe", "Probe action", 1),
        (3072, "duplicate", "Duplicate mount", 2),
        (4096, "pressed", "Pressed action", 3),
    ] {
        let raw = serde_json::json!({"rev": rev, "root": {"type":"button","key":"probe-button","label":label,"on":{"press":handler}}}).to_string();
        // Canonical render-result content: variant discriminant 1 (json), string at +4,
        // with zeroed optional meta/focus following the content. Data segments remain in memory.
        let mut ret = [0u8; 12];
        ret[0] = 1;
        ret[4..8].copy_from_slice(&(n as i32 + 128).to_le_bytes());
        ret[8..12].copy_from_slice(&(raw.len() as i32).to_le_bytes());
        data.active(0, &ConstExpr::i32_const(n), ret);
        data.active(0, &ConstExpr::i32_const(n + 128), raw.bytes());
    }
    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&funcs)
        .section(&memory)
        .section(&globals)
        .section(&exports)
        .section(&code)
        .section(&data)
        .section(&CustomSection {
            name: "component-type:mock-reader-popup".into(),
            data: component_type.into(),
        });
    ComponentEncoder::default()
        .module(&module.finish())
        .map_err(|e| format!("{e:#}"))?
        .validate(true)
        .encode()
        .map_err(|e| format!("{e:#}"))
}
