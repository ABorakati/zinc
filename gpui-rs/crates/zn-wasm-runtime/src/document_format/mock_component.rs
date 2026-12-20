//! Deterministic, format-agnostic mock `document-format` WebAssembly component for tests.
//!
//! Builds a valid `zinc:plugin/document-format@0.1.0` component in memory using `wasm-encoder`,
//! `wit-parser`, and `wit-component` against the repository's real `types.wit` and `format.wit`.
//! This guarantees always-on CI coverage across `zn-wasm-runtime`, `zn-ui-reader`, and
//! `zn-ui-tests` with zero external build steps and zero silent skips.
//!
//! Synthetic test file format (`.znmock`, MIME `application/x-znmock`):
//! - Bytes `0..7`: magic header `b"ZNMOCK\0"` (`5A 4E 4D 4F 43 4B 00`)
//! - Byte `7`: page count (`u8`, must be `>= 1`)
//! - Remaining bytes: arbitrary payload (ignored by the mock decoder)

use std::sync::OnceLock;

use serde_json::{Value, json};
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, CustomSection, DataSection, ExportKind, ExportSection,
    Function, FunctionSection, GlobalSection, GlobalType, Instruction as I, MemArg, MemArgTarget,
    MemorySection, MemoryType, Module, TypeSection, ValType,
};
use wit_component::{ComponentEncoder, StringEncoding, metadata};
use wit_parser::{Resolve, UnresolvedPackageGroup};

pub const MOCK_PLUGIN_ID: &str = "mock-format@zinc.test";
pub const MOCK_PLUGIN_NAME: &str = "MockDoc Reader";
pub const MOCK_FORMAT_LABEL: &str = "MockDoc";
pub const MOCK_EXTENSION: &str = "znmock";
pub const MOCK_MIME: &str = "application/x-znmock";
pub const MOCK_MAGIC: &[u8] = b"ZNMOCK\0";
pub const MOCK_SIGNATURE_HEX: &str = "5A 4E 4D 4F 43 4B 00";

const TYPES_WIT: &str = include_str!("../../../../../plugin-api/wit/types.wit");
const FORMAT_WIT: &str = include_str!("../../../../../plugin-api/wit/format.wit");
const MOCK_WORLD_WIT: &str = "world mock-format {\n  export document-format;\n}\n";

const DATA_BASE: u32 = 256;
const RET_PTR: i32 = 1024;
const HEAP_START: i32 = 4096;

const G_BUMP: u32 = 0;
const G_PAGES: u32 = 1;

const FN_REALLOC: u32 = 0;

/// Returns a valid plugin manifest declaring the synthetic `.znmock` document format.
pub fn mock_manifest() -> Value {
    json!({
        "manifest_version": 1,
        "id": MOCK_PLUGIN_ID,
        "name": MOCK_PLUGIN_NAME,
        "version": "0.1.0",
        "description": "Deterministic format-agnostic test document plugin.",
        "zinc": { "api_version": "0.1" },
        "main": { "wasm": "plugin.wasm", "world": "plugin-format", "language": "rust" },
        "activation_events": ["onDocumentOpen"],
        "permissions": { "capabilities": [] },
        "document_format": {
            "label": MOCK_FORMAT_LABEL,
            "extensions": [MOCK_EXTENSION],
            "mime_types": [MOCK_MIME],
            "signatures": [{ "offset": 0, "hex": MOCK_SIGNATURE_HEX }],
            "max_file_mb": 512
        }
    })
}

/// Builds a deterministic `.znmock` document with `pages` pages.
pub fn mock_document_bytes(pages: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(MOCK_MAGIC);
    out.push(pages);
    out.extend_from_slice(b"mockdoc1");
    out
}

/// Returns the encoded `zinc:plugin/document-format@0.1.0` WebAssembly component bytes.
/// Built once per process and cached.
pub fn build_mock_document_format_component() -> Result<Vec<u8>, String> {
    static BYTES: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
    BYTES.get_or_init(encode_component).clone()
}

struct DataBuilder {
    base: u32,
    bytes: Vec<u8>,
}

impl DataBuilder {
    fn new(base: u32) -> Self {
        Self {
            base,
            bytes: Vec::new(),
        }
    }

    fn add(&mut self, s: &[u8]) -> (i32, i32) {
        let ptr = (self.base as usize + self.bytes.len()) as i32;
        self.bytes.extend_from_slice(s);
        (ptr, s.len() as i32)
    }
}

fn m(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        target: MemArgTarget::Memory(0),
        ordering: None,
    }
}

fn emit_store_word(
    f: &mut Function,
    base_local: u32,
    index: u64,
    text: (i32, i32),
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    line: i32,
) {
    let off = index * 28;
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(text.0));
    f.instruction(&I::I32Store(m(off, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(text.1));
    f.instruction(&I::I32Store(m(off + 4, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::F32Const(x.into()));
    f.instruction(&I::F32Store(m(off + 8, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::F32Const(y.into()));
    f.instruction(&I::F32Store(m(off + 12, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::F32Const(w.into()));
    f.instruction(&I::F32Store(m(off + 16, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::F32Const(h.into()));
    f.instruction(&I::F32Store(m(off + 20, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(line));
    f.instruction(&I::I32Store(m(off + 24, 2)));
}

fn emit_store_outline(
    f: &mut Function,
    base_local: u32,
    index: u64,
    title: (i32, i32),
    level: i32,
    page: i32,
) {
    let off = index * 24;
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(title.0));
    f.instruction(&I::I32Store(m(off, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(title.1));
    f.instruction(&I::I32Store(m(off + 4, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(level));
    f.instruction(&I::I32Store(m(off + 8, 2)));
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(page));
    f.instruction(&I::I32Store(m(off + 12, 2)));
    // y: option<f32> = None (discriminant 0 at +16)
    f.instruction(&I::LocalGet(base_local));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Store8(m(off + 16, 0)));
}

fn emit_alloc(f: &mut Function, size_instructions: impl FnOnce(&mut Function)) {
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(4));
    size_instructions(f);
    f.instruction(&I::Call(FN_REALLOC));
}

fn encode_core_module(component_type_section: &[u8]) -> Vec<u8> {
    let mut data = DataBuilder::new(DATA_BASE);
    let s_title = data.add(b"Mock Document");
    let s_err_magic = data.add(b"invalid znmock header");
    let s_err_page = data.add(b"page out of range");
    let s_zinc = data.add(b"Zinc");
    let s_mock = data.add(b"Mock");
    let s_sample = data.add(b"sample");
    let s_chapter = data.add(b"Chapter");
    let s_quokka = data.add(b"quokka");
    let s_section = data.add(b"Section");
    let s_out0 = data.add(b"Introduction");
    let s_out1 = data.add(b"Chapter two");
    let s_out2 = data.add(b"Section 2.1");
    let s_uri = data.add(b"https://example.org/");

    let mut module = Module::new();

    // Type section:
    // 0: (i32, i32, i32, i32) -> i32  (cabi_realloc)
    // 1: (i32, i32) -> i32            (open, page-words, page-links)
    // 2: (i32, i32, i32) -> i32       (render-page)
    // 3: () -> i32                    (outline)
    let mut types = TypeSection::new();
    types.ty().function([ValType::I32; 4], [ValType::I32]);
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    types.ty().function([ValType::I32; 3], [ValType::I32]);
    types.ty().function([], [ValType::I32]);
    module.section(&types);

    // Function section:
    // 0: cabi_realloc (type 0)
    // 1: open (type 1)
    // 2: render-page (type 2)
    // 3: page-words (type 1)
    // 4: outline (type 3)
    // 5: page-links (type 1)
    let mut funcs = FunctionSection::new();
    funcs.function(0);
    funcs.function(1);
    funcs.function(2);
    funcs.function(1);
    funcs.function(3);
    funcs.function(1);
    module.section(&funcs);

    // Memory section: 1 initial page (64 KiB), growable.
    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: 1,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&memories);

    // Global section: bump pointer + page count.
    let mut globals = GlobalSection::new();
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(HEAP_START),
    );
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(0),
    );
    module.section(&globals);

    // Export section.
    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("cabi_realloc", ExportKind::Func, 0);
    exports.export(
        "zinc:plugin/document-format@0.1.0#open",
        ExportKind::Func,
        1,
    );
    exports.export(
        "zinc:plugin/document-format@0.1.0#render-page",
        ExportKind::Func,
        2,
    );
    exports.export(
        "zinc:plugin/document-format@0.1.0#page-words",
        ExportKind::Func,
        3,
    );
    exports.export(
        "zinc:plugin/document-format@0.1.0#outline",
        ExportKind::Func,
        4,
    );
    exports.export(
        "zinc:plugin/document-format@0.1.0#page-links",
        ExportKind::Func,
        5,
    );
    module.section(&exports);

    let mut code = CodeSection::new();

    // ---- Function 0: cabi_realloc(old_ptr=0, old_size=1, align=2, new_size=3) -> i32 ----
    {
        // Locals: 4=ptr, 5=end, 6=cur_bytes, 7=need_pages
        let mut f = Function::new([(4, ValType::I32)]);
        // align_mask = align - 1 (at least 3 so ptr is 4-byte aligned)
        // ptr = (G_BUMP + (align - 1)) & !(align - 1)
        f.instruction(&I::GlobalGet(G_BUMP));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Sub);
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Sub);
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::I32Xor);
        f.instruction(&I::I32And);
        f.instruction(&I::LocalSet(4));

        // end = ptr + new_size
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(5));

        // cur_bytes = memory.size(0) << 16
        f.instruction(&I::MemorySize(0));
        f.instruction(&I::I32Const(16));
        f.instruction(&I::I32Shl);
        f.instruction(&I::LocalSet(6));

        // if end > cur_bytes (unsigned) -> grow
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32GtU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Sub);
        f.instruction(&I::I32Const(65535));
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Const(16));
        f.instruction(&I::I32ShrU);
        f.instruction(&I::LocalSet(7));
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::MemoryGrow(0));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::I32Eq);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::Unreachable);
        f.instruction(&I::End);
        f.instruction(&I::End);

        // G_BUMP = end; return ptr
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::GlobalSet(G_BUMP));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::End);
        code.function(&f);
    }

    // ---- Function 1: open(ptr=0, len=1) -> retptr ----
    {
        // Locals: 2=pages, 3=list_ptr, 4=i
        let mut f = Function::new([(3, ValType::I32)]);

        // Block $invalid: break out to error return if header is invalid.
        f.instruction(&I::Block(BlockType::Empty));

        // if len < 8 -> br $invalid
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Const(8));
        f.instruction(&I::I32LtU);
        f.instruction(&I::BrIf(0));

        // Verify MOCK_MAGIC bytes 0..7
        for (idx, &byte) in MOCK_MAGIC.iter().enumerate() {
            f.instruction(&I::LocalGet(0));
            f.instruction(&I::I32Load8U(m(idx as u64, 0)));
            f.instruction(&I::I32Const(byte as i32));
            f.instruction(&I::I32Ne);
            f.instruction(&I::BrIf(0));
        }

        // pages = ptr[7]; if pages == 0 -> br $invalid
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Load8U(m(7, 0)));
        f.instruction(&I::LocalTee(2));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));

        // Store page count in instance global.
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::GlobalSet(G_PAGES));

        // Allocate list<page-size> (pages * 8 bytes).
        emit_alloc(&mut f, |f| {
            f.instruction(&I::LocalGet(2));
            f.instruction(&I::I32Const(8));
            f.instruction(&I::I32Mul);
        });
        f.instruction(&I::LocalSet(3));

        // Populate each page size as 612.0 x 792.0 pt (US Letter).
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Empty));
        // list_ptr + i * 8
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(8));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Add);
        f.instruction(&I::F32Const(612.0f32.into()));
        f.instruction(&I::F32Store(m(0, 2)));

        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(8));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Add);
        f.instruction(&I::F32Const(792.0f32.into()));
        f.instruction(&I::F32Store(m(4, 2)));

        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::Br(1));
        f.instruction(&I::End);
        f.instruction(&I::End);

        // Write Ok(DocumentInfo { pages, title: Some("Mock Document") })
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Store(m(4, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(1)); // Some
        f.instruction(&I::I32Store8(m(12, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(s_title.0));
        f.instruction(&I::I32Store(m(16, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(s_title.1));
        f.instruction(&I::I32Store(m(20, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::Return);

        f.instruction(&I::End); // end $invalid block

        // Err(invalid-argument("invalid znmock header"))
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(1)); // Err
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(1)); // invalid-argument
        f.instruction(&I::I32Store8(m(4, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(s_err_magic.0));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(s_err_magic.1));
        f.instruction(&I::I32Store(m(12, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::End);
        code.function(&f);
    }

    // ---- Function 2: render-page(page=0, width=1, height=2) -> retptr ----
    {
        // Locals: 3=total_bytes, 4=buf, 5=y, 6=x, 7=pixel_val, 8=dst
        let mut f = Function::new([(6, ValType::I32)]);

        // If page >= G_PAGES -> Err(invalid-argument)
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::GlobalGet(G_PAGES));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(1)); // Err
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(1)); // invalid-argument
        f.instruction(&I::I32Store8(m(4, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(s_err_page.0));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(s_err_page.1));
        f.instruction(&I::I32Store(m(12, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        // total_bytes = width * height * 4
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Const(4));
        f.instruction(&I::I32Mul);
        f.instruction(&I::LocalSet(3));

        // buf = cabi_realloc(0, 0, 4, total_bytes)
        emit_alloc(&mut f, |f| {
            f.instruction(&I::LocalGet(3));
        });
        f.instruction(&I::LocalSet(4));

        // Draw white paper (0xFFFFFFFF) with a dark ink rectangle covering [w/10..9w/10, h/10..h/4].
        // Little-endian RGBA [24, 32, 48, 255] == 0xFF302018u32 as i32.
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(5)); // y = 0
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Empty));

        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(6)); // x = 0
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Empty));

        // Default white pixel: 0xFFFFFFFF (-1)
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::LocalSet(7));

        // Check ink band: y * 10 >= height && y * 4 < height && x * 10 >= width && x * 10 < width * 9
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(10));
        f.instruction(&I::I32Mul);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32GeU);

        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(4));
        f.instruction(&I::I32Mul);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32LtU);
        f.instruction(&I::I32And);

        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(10));
        f.instruction(&I::I32Mul);
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32GeU);
        f.instruction(&I::I32And);

        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(10));
        f.instruction(&I::I32Mul);
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Const(9));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32LtU);
        f.instruction(&I::I32And);

        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(0xFF30_2018_u32 as i32));
        f.instruction(&I::LocalSet(7));
        f.instruction(&I::End);

        // dst = buf + (y * width + x) * 4
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Mul);
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Const(4));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(8));

        f.instruction(&I::LocalGet(8));
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::I32Store(m(0, 2)));

        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::Br(1));
        f.instruction(&I::End);
        f.instruction(&I::End);

        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(5));
        f.instruction(&I::Br(1));
        f.instruction(&I::End);
        f.instruction(&I::End);

        // Write Ok(PageImage { width, height, rgba })
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Store(m(4, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Store(m(12, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Store(m(16, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::End);
        code.function(&f);
    }

    // ---- Function 3: page-words(pages_ptr=0, pages_len=1) -> retptr ----
    {
        // Locals: 2=out_ptr, 3=out_count, 4=i, 5=pg, 6=words_ptr, 7=words_len, 8=entry_ptr
        let mut f = Function::new([(7, ValType::I32)]);

        emit_alloc(&mut f, |f| {
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::I32Const(12));
            f.instruction(&I::I32Mul);
        });
        f.instruction(&I::LocalSet(2));

        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(4));

        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Empty));

        // pg = pages_ptr[i]
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(4));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Load(m(0, 2)));
        f.instruction(&I::LocalSet(5));

        f.instruction(&I::LocalGet(5));
        f.instruction(&I::GlobalGet(G_PAGES));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Empty));

        // Page 0: ["Zinc", "Mock", "sample"]
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::If(BlockType::Empty));
        emit_alloc(&mut f, |f| {
            f.instruction(&I::I32Const(3 * 28));
        });
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::I32Const(3));
        f.instruction(&I::LocalSet(7));
        emit_store_word(&mut f, 6, 0, s_zinc, 0.10, 0.10, 0.12, 0.04, 0);
        emit_store_word(&mut f, 6, 1, s_mock, 0.24, 0.10, 0.12, 0.04, 0);
        emit_store_word(&mut f, 6, 2, s_sample, 0.38, 0.10, 0.16, 0.04, 0);
        f.instruction(&I::Else);
        // Page 1: ["Chapter", "quokka"], Page 2+: ["Section", "quokka"]
        emit_alloc(&mut f, |f| {
            f.instruction(&I::I32Const(2 * 28));
        });
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::LocalSet(7));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Eq);
        f.instruction(&I::If(BlockType::Empty));
        emit_store_word(&mut f, 6, 0, s_chapter, 0.10, 0.10, 0.18, 0.04, 0);
        f.instruction(&I::Else);
        emit_store_word(&mut f, 6, 0, s_section, 0.10, 0.10, 0.18, 0.04, 0);
        f.instruction(&I::End);
        emit_store_word(&mut f, 6, 1, s_quokka, 0.30, 0.10, 0.16, 0.04, 0);
        f.instruction(&I::End);

        // entry_ptr = out_ptr + out_count * 12
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Const(12));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(8));

        f.instruction(&I::LocalGet(8));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Store(m(0, 2)));
        f.instruction(&I::LocalGet(8));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Store(m(4, 2)));
        f.instruction(&I::LocalGet(8));
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::I32Store(m(8, 2)));

        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::End); // end if pg < G_PAGES

        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::Br(1));
        f.instruction(&I::End);
        f.instruction(&I::End);

        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Store(m(4, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::End);
        code.function(&f);
    }

    // ---- Function 4: outline() -> retptr ----
    {
        // Locals: 0=count, 1=out_ptr
        let mut f = Function::new([(2, ValType::I32)]);

        // count = min(G_PAGES, 3)
        f.instruction(&I::GlobalGet(G_PAGES));
        f.instruction(&I::LocalSet(0));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Const(3));
        f.instruction(&I::I32GtU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(3));
        f.instruction(&I::LocalSet(0));
        f.instruction(&I::End);

        emit_alloc(&mut f, |f| {
            f.instruction(&I::LocalGet(0));
            f.instruction(&I::I32Const(24));
            f.instruction(&I::I32Mul);
        });
        f.instruction(&I::LocalSet(1));

        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        emit_store_outline(&mut f, 1, 0, s_out0, 0, 0);
        f.instruction(&I::End);

        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        emit_store_outline(&mut f, 1, 1, s_out1, 0, 1);
        f.instruction(&I::End);

        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Const(3));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        emit_store_outline(&mut f, 1, 2, s_out2, 1, 2);
        f.instruction(&I::End);

        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Store(m(4, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::End);
        code.function(&f);
    }

    // ---- Function 5: page-links(pages_ptr=0, pages_len=1) -> retptr ----
    {
        // Locals: 2=i, 3=has_p0, 4=count, 5=out_ptr
        let mut f = Function::new([(4, ValType::I32)]);

        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(2));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(3));

        // Scan requested pages for page 0.
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Const(4));
        f.instruction(&I::I32Mul);
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Load(m(0, 2)));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(2));
        f.instruction(&I::Br(1));
        f.instruction(&I::End);
        f.instruction(&I::End);

        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(5));

        f.instruction(&I::LocalGet(3));
        f.instruction(&I::GlobalGet(G_PAGES));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32GeU);
        f.instruction(&I::I32And);
        f.instruction(&I::If(BlockType::Empty));

        // count = G_PAGES >= 2 ? 2 : 1
        f.instruction(&I::I32Const(1));
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::GlobalGet(G_PAGES));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::End);

        emit_alloc(&mut f, |f| {
            f.instruction(&I::LocalGet(4));
            f.instruction(&I::I32Const(36));
            f.instruction(&I::I32Mul);
        });
        f.instruction(&I::LocalSet(5));

        // Link 0: page=0, rect=(0.1, 0.2, 0.2, 0.05), target=Uri("https://example.org/")
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store(m(0, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.10f32.into()));
        f.instruction(&I::F32Store(m(4, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.20f32.into()));
        f.instruction(&I::F32Store(m(8, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.20f32.into()));
        f.instruction(&I::F32Store(m(12, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.05f32.into()));
        f.instruction(&I::F32Store(m(16, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(0)); // LinkTarget::Uri
        f.instruction(&I::I32Store8(m(20, 0)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(s_uri.0));
        f.instruction(&I::I32Store(m(24, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(s_uri.1));
        f.instruction(&I::I32Store(m(28, 2)));

        // Link 1 (when count >= 2): page=0, rect=(0.1, 0.3, 0.2, 0.05), target=Page { page: 1, y: None }
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(2));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store(m(36, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.10f32.into()));
        f.instruction(&I::F32Store(m(40, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.30f32.into()));
        f.instruction(&I::F32Store(m(44, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.20f32.into()));
        f.instruction(&I::F32Store(m(48, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::F32Const(0.05f32.into()));
        f.instruction(&I::F32Store(m(52, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(1)); // LinkTarget::Page
        f.instruction(&I::I32Store8(m(56, 0)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(1)); // target.page = 1
        f.instruction(&I::I32Store(m(60, 2)));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(0)); // target.y = None
        f.instruction(&I::I32Store8(m(64, 0)));
        f.instruction(&I::End);

        f.instruction(&I::End); // end if has_p0

        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32Store8(m(0, 0)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Store(m(4, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Store(m(8, 2)));
        f.instruction(&I::I32Const(RET_PTR));
        f.instruction(&I::End);
        code.function(&f);
    }

    module.section(&code);

    // Data section: string constants at DATA_BASE.
    let mut data_sec = DataSection::new();
    data_sec.active(0, &ConstExpr::i32_const(DATA_BASE as i32), data.bytes);
    module.section(&data_sec);

    // Embed WIT component-type metadata so `wit_component::ComponentEncoder` lifts exports.
    module.section(&CustomSection {
        name: "component-type:mock-format".into(),
        data: component_type_section.into(),
    });

    module.finish()
}

fn encode_component() -> Result<Vec<u8>, String> {
    let strip_package_header = |src: &str| -> String {
        src.lines()
            .filter(|line| !line.trim_start().starts_with("package "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let combined_wit = format!(
        "package zinc:plugin@0.1.0;\n{}\n{}\n{}\n",
        strip_package_header(TYPES_WIT),
        strip_package_header(FORMAT_WIT),
        MOCK_WORLD_WIT
    );
    let mut resolve = Resolve::new();
    let group = UnresolvedPackageGroup::parse("mock-format.wit", &combined_wit)
        .map_err(|e| format!("parse zinc:plugin WIT files: {e:?}"))?;
    let pkg = resolve
        .push_group(group)
        .map_err(|e| format!("push zinc:plugin WIT package: {e:#}"))?;
    let world = resolve
        .select_world(&[pkg], Some("mock-format"))
        .map_err(|e| format!("select mock-format world: {e:#}"))?;
    let type_section = metadata::encode(&resolve, world, StringEncoding::UTF8, None, false)
        .map_err(|e| format!("encode WIT component-type metadata: {e:#}"))?;
    let core_wasm = encode_core_module(&type_section);
    ComponentEncoder::default()
        .module(&core_wasm)
        .map_err(|e| format!("attach core module: {e:#}"))?
        .validate(true)
        .encode()
        .map_err(|e| format!("encode mock document-format component: {e:#}"))
}
