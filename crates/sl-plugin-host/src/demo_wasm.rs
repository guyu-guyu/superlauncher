//! Pure-Rust minimal valid WebAssembly 1.0 binary builders for:
//! 1. The built-in one-click demo external plugin (`demo.uuid-tools/plugin.wasm`),
//!    which matches `uuid` / `demo` / `wasm`, dynamically generates an RFC-4122 v4-formatted
//!    UUID on each search, and returns `CopyText` on `sl_execute`.
//! 2. Test helper modules (infinite-loop module for Fuel circuit-breaker tests and
//!    a widget-exporting module for `sl_widgets` tests).

/// Built-in demo plugin ID installed by `PluginHost::install_demo_wasm_plugin`.
pub const DEMO_WASM_PLUGIN_ID: &str = "demo.uuid-tools";

/// Default `plugin.toml` manifest for the one-click demo WASM plugin.
pub const DEMO_WASM_PLUGIN_TOML: &str = r#"[plugin]
id = "demo.uuid-tools"
name = "UUID 工具箱 (WASM 示例)"
version = "0.1.0"
description = "基于 wasmi 沙箱运行的第三方 WASM 示例插件：输入 uuid / demo / wasm 动态生成随机 UUID 并一键复制到剪贴板。"
entry = "plugin.wasm"

[[triggers]]
keyword = "uuid"
description = "生成随机 UUID 并复制到剪贴板"

[[triggers]]
keyword = "demo"
description = "体验第三方 WASM 插件示例"

[[triggers]]
keyword = "wasm"
description = "测试 wasmi 沙箱插件"
"#;

// ---------------------------------------------------------------------------
// Minimal WebAssembly 1.0 Binary Encoder
// ---------------------------------------------------------------------------

fn push_uleb128(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn push_sleb128_i32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        } else {
            out.push(byte | 0x80);
        }
    }
}

fn push_sleb128_i64(out: &mut Vec<u8>, mut val: i64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        } else {
            out.push(byte | 0x80);
        }
    }
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_uleb128(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn push_section(wasm: &mut Vec<u8>, id: u8, payload: &[u8]) {
    wasm.push(id);
    push_uleb128(wasm, payload.len() as u32);
    wasm.extend_from_slice(payload);
}

fn encode_func_body(locals: &[(u32, u8)], code: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    push_uleb128(&mut body, locals.len() as u32);
    for &(count, valtype) in locals {
        push_uleb128(&mut body, count);
        body.push(valtype);
    }
    body.extend_from_slice(code);
    body.push(0x0B); // end
    let mut framed = Vec::new();
    push_uleb128(&mut framed, body.len() as u32);
    framed.extend_from_slice(&body);
    framed
}

fn emit_i32_const(code: &mut Vec<u8>, val: i32) {
    code.push(0x41);
    push_sleb128_i32(code, val);
}

fn emit_i64_const(code: &mut Vec<u8>, val: i64) {
    code.push(0x42);
    push_sleb128_i64(code, val);
}

fn emit_local_get(code: &mut Vec<u8>, idx: u32) {
    code.push(0x20);
    push_uleb128(code, idx);
}

fn emit_local_set(code: &mut Vec<u8>, idx: u32) {
    code.push(0x21);
    push_uleb128(code, idx);
}

fn emit_i32_load(code: &mut Vec<u8>) {
    code.extend_from_slice(&[0x28, 0x02, 0x00]); // align=4, offset=0
}

fn emit_i32_load8_u(code: &mut Vec<u8>) {
    code.extend_from_slice(&[0x2D, 0x00, 0x00]); // align=1, offset=0
}

fn emit_i32_store(code: &mut Vec<u8>) {
    code.extend_from_slice(&[0x36, 0x02, 0x00]); // align=4, offset=0
}

fn emit_i32_store8(code: &mut Vec<u8>) {
    code.extend_from_slice(&[0x3A, 0x00, 0x00]); // align=1, offset=0
}

fn emit_call(code: &mut Vec<u8>, func_idx: u32) {
    code.push(0x10);
    push_uleb128(code, func_idx);
}

const VALTYPE_I32: u8 = 0x7F;
const VALTYPE_I64: u8 = 0x7E;

// ---------------------------------------------------------------------------
// Demo UUID WASM Plugin Binary Builder
// ---------------------------------------------------------------------------

/// Build a real, self-contained, valid `.wasm` binary implementing SuperLauncher WASM ABI v1:
/// - `memory` (2 pages = 128 KiB)
/// - `sl_alloc(len: i32) -> i32`
/// - `sl_search(ptr: i32, len: i32) -> i64` (matches `uuid`, `demo`, `wasm`; generates dynamic UUID v4)
/// - `sl_execute(ptr: i32, len: i32) -> i64` (returns `{"type":"copy_text","text":"<uuid>"}`)
pub fn build_demo_uuid_wasm() -> Vec<u8> {
    // Fixed linear memory layout:
    // 0x0010: "0123456789abcdef" (16 bytes)
    // 0x0020: "[]" (2 bytes)
    // 0x0040: current 36-char UUID buffer
    // 0x0080: bump_ptr (u32, initialized to 0x2000)
    // 0x0084: prng_state (u32, initialized to 0x1357_9BDF)
    // 0x0100: search JSON prefix
    // 0x0200: search JSON middle
    // 0x0300: search JSON suffix
    // 0x0380: execute JSON prefix
    // 0x03C0: execute JSON suffix
    // 0x0400: search output buffer
    // 0x0500: execute output buffer
    // 0x2000..0xE000: bump allocation arena for host input JSON

    const HEX_ADDR: i32 = 0x0010;
    const EMPTY_ARR_ADDR: i32 = 0x0020;
    const UUID_ADDR: i32 = 0x0040;
    const BUMP_PTR_ADDR: i32 = 0x0080;
    const PRNG_ADDR: i32 = 0x0084;
    const SEARCH_PREFIX_ADDR: i32 = 0x0100;
    const SEARCH_MID_ADDR: i32 = 0x0200;
    const SEARCH_SUFFIX_ADDR: i32 = 0x0300;
    const EXEC_PREFIX_ADDR: i32 = 0x0380;
    const EXEC_SUFFIX_ADDR: i32 = 0x03C0;
    const SEARCH_OUT_ADDR: i32 = 0x0400;
    const EXEC_OUT_ADDR: i32 = 0x0500;
    const ARENA_START: i32 = 0x2000;
    const ARENA_LIMIT: i32 = 0xE000;

    let search_prefix = r#"[{"id":"demo.uuid.copy","title":"生成随机 UUID","subtitle":""#;
    let search_mid = r#"","badge":"ID","score":920,"action_id":"copy_uuid","action_payload":""#;
    let search_suffix = r#""}]"#;
    let exec_prefix = r#"{"type":"copy_text","text":""#;
    let exec_suffix = r#""}"#;
    let init_uuid = "550e8400-e29b-41d4-a716-446655440000";

    // Function indices:
    // 0: memcpy(dst: i32, src: i32, len: i32) -> ()         [type 0]
    // 1: sl_alloc(len: i32) -> i32                         [type 1]
    // 2: sl_search(ptr: i32, len: i32) -> i64              [type 2]
    // 3: sl_execute(ptr: i32, len: i32) -> i64             [type 2]

    // Type section
    let mut type_sec = Vec::new();
    push_uleb128(&mut type_sec, 3);
    // type 0: (i32, i32, i32) -> ()
    type_sec.extend_from_slice(&[0x60, 3, VALTYPE_I32, VALTYPE_I32, VALTYPE_I32, 0]);
    // type 1: (i32) -> (i32)
    type_sec.extend_from_slice(&[0x60, 1, VALTYPE_I32, 1, VALTYPE_I32]);
    // type 2: (i32, i32) -> (i64)
    type_sec.extend_from_slice(&[0x60, 2, VALTYPE_I32, VALTYPE_I32, 1, VALTYPE_I64]);

    // Function section
    let mut func_sec = Vec::new();
    push_uleb128(&mut func_sec, 4);
    func_sec.extend_from_slice(&[0, 1, 2, 2]);

    // Memory section: 1 memory, min 2 pages (128 KiB)
    let mem_sec = vec![1, 0x00, 2];

    // Export section
    let mut export_sec = Vec::new();
    push_uleb128(&mut export_sec, 4);
    // "memory" -> memory 0
    push_str(&mut export_sec, "memory");
    export_sec.extend_from_slice(&[0x02, 0]);
    // "sl_alloc" -> func 1
    push_str(&mut export_sec, "sl_alloc");
    export_sec.extend_from_slice(&[0x00, 1]);
    // "sl_search" -> func 2
    push_str(&mut export_sec, "sl_search");
    export_sec.extend_from_slice(&[0x00, 2]);
    // "sl_execute" -> func 3
    push_str(&mut export_sec, "sl_execute");
    export_sec.extend_from_slice(&[0x00, 3]);

    // Func 0: memcpy(dst=0, src=1, len=2), local i=3
    let func0 = {
        let mut c = Vec::new();
        emit_i32_const(&mut c, 0);
        emit_local_set(&mut c, 3);
        c.extend_from_slice(&[0x02, 0x40]); // block
        c.extend_from_slice(&[0x03, 0x40]); // loop
        // if i >= len: br 1
        emit_local_get(&mut c, 3);
        emit_local_get(&mut c, 2);
        c.push(0x4F); // i32.ge_u
        c.extend_from_slice(&[0x0D, 1]); // br_if 1
        // mem[dst + i] = mem[src + i]
        emit_local_get(&mut c, 0);
        emit_local_get(&mut c, 3);
        c.push(0x6A); // i32.add
        emit_local_get(&mut c, 1);
        emit_local_get(&mut c, 3);
        c.push(0x6A); // i32.add
        emit_i32_load8_u(&mut c);
        emit_i32_store8(&mut c);
        // i += 1
        emit_local_get(&mut c, 3);
        emit_i32_const(&mut c, 1);
        c.push(0x6A);
        emit_local_set(&mut c, 3);
        c.extend_from_slice(&[0x0C, 0]); // br 0
        c.push(0x0B); // end loop
        c.push(0x0B); // end block
        encode_func_body(&[(1, VALTYPE_I32)], &c)
    };

    // Func 1: sl_alloc(len=0) -> i32, locals: cur=1, next=2
    let func1 = {
        let mut c = Vec::new();
        // cur = mem[BUMP_PTR_ADDR]
        emit_i32_const(&mut c, BUMP_PTR_ADDR);
        emit_i32_load(&mut c);
        emit_local_set(&mut c, 1);
        // next = cur + len
        emit_local_get(&mut c, 1);
        emit_local_get(&mut c, 0);
        c.push(0x6A);
        emit_local_set(&mut c, 2);
        // if next >= ARENA_LIMIT { cur = ARENA_START; next = ARENA_START + len; }
        emit_local_get(&mut c, 2);
        emit_i32_const(&mut c, ARENA_LIMIT);
        c.push(0x4F); // i32.ge_u
        c.extend_from_slice(&[0x04, 0x40]); // if
        emit_i32_const(&mut c, ARENA_START);
        emit_local_set(&mut c, 1);
        emit_i32_const(&mut c, ARENA_START);
        emit_local_get(&mut c, 0);
        c.push(0x6A);
        emit_local_set(&mut c, 2);
        c.push(0x0B); // end if
        // mem[BUMP_PTR_ADDR] = next
        emit_i32_const(&mut c, BUMP_PTR_ADDR);
        emit_local_get(&mut c, 2);
        emit_i32_store(&mut c);
        // return cur
        emit_local_get(&mut c, 1);
        encode_func_body(&[(2, VALTYPE_I32)], &c)
    };

    // Func 2: sl_search(ptr=0, len=1) -> i64
    // Locals: i=2, matched=3, word=4, state=5, k=6, nibble=7
    let func2 = {
        let mut c = Vec::new();
        // matched = 0; i = 0
        emit_i32_const(&mut c, 0);
        emit_local_set(&mut c, 3);
        emit_i32_const(&mut c, 0);
        emit_local_set(&mut c, 2);

        // Scan 4-byte windows case-insensitively for "uuid", "demo", "wasm"
        c.extend_from_slice(&[0x02, 0x40]); // block
        c.extend_from_slice(&[0x03, 0x40]); // loop
        // if i + 4 > len: br 1  (i.e. len < 4 || i > len - 4 -> i + 4 > len)
        emit_local_get(&mut c, 2);
        emit_i32_const(&mut c, 4);
        c.push(0x6A); // i + 4
        emit_local_get(&mut c, 1);
        c.push(0x4B); // i32.gt_u
        c.extend_from_slice(&[0x0D, 1]); // br_if 1

        // word = (b0|0x20) | ((b1|0x20)<<8) | ((b2|0x20)<<16) | ((b3|0x20)<<24)
        for byte_off in 0..4 {
            emit_local_get(&mut c, 0);
            emit_local_get(&mut c, 2);
            c.push(0x6A);
            if byte_off > 0 {
                emit_i32_const(&mut c, byte_off);
                c.push(0x6A);
            }
            emit_i32_load8_u(&mut c);
            emit_i32_const(&mut c, 0x20);
            c.push(0x72); // i32.or (ASCII lowercase for letters)
            if byte_off > 0 {
                emit_i32_const(&mut c, byte_off * 8);
                c.push(0x74); // i32.shl
                c.push(0x72); // i32.or with accumulator
            }
        }
        emit_local_set(&mut c, 4);

        // Check against "uuid" (0x64697575), "demo" (0x6f6d6564), "wasm" (0x6d736177)
        let keywords: [i32; 3] = [
            u32::from_le_bytes(*b"uuid") as i32,
            u32::from_le_bytes(*b"demo") as i32,
            u32::from_le_bytes(*b"wasm") as i32,
        ];
        for (idx, &kw) in keywords.iter().enumerate() {
            emit_local_get(&mut c, 4);
            emit_i32_const(&mut c, kw);
            c.push(0x46); // i32.eq
            if idx > 0 {
                c.push(0x72); // i32.or
            }
        }
        c.extend_from_slice(&[0x04, 0x40]); // if matched
        emit_i32_const(&mut c, 1);
        emit_local_set(&mut c, 3);
        c.extend_from_slice(&[0x0C, 2]); // br 2 (break out of outer block)
        c.push(0x0B); // end if

        // i += 1
        emit_local_get(&mut c, 2);
        emit_i32_const(&mut c, 1);
        c.push(0x6A);
        emit_local_set(&mut c, 2);
        c.extend_from_slice(&[0x0C, 0]); // br 0
        c.push(0x0B); // end loop
        c.push(0x0B); // end block

        // If not matched -> return (EMPTY_ARR_ADDR << 32) | 2
        emit_local_get(&mut c, 3);
        c.push(0x45); // i32.eqz
        c.extend_from_slice(&[0x04, 0x40]); // if
        emit_i64_const(&mut c, ((EMPTY_ARR_ADDR as i64) << 32) | 2);
        c.push(0x0F); // return
        c.push(0x0B); // end if

        // Advance PRNG state: state = mem[PRNG_ADDR] ^ (len * 2654435761)
        emit_i32_const(&mut c, PRNG_ADDR);
        emit_i32_load(&mut c);
        emit_local_get(&mut c, 1);
        emit_i32_const(&mut c, 0x9E37_79B1_u32 as i32);
        c.push(0x6C); // i32.mul
        c.push(0x73); // i32.xor
        emit_local_set(&mut c, 5);

        // Generate 36-char RFC-4122 v4-formatted UUID at UUID_ADDR
        emit_i32_const(&mut c, 0);
        emit_local_set(&mut c, 6); // k = 0
        c.extend_from_slice(&[0x02, 0x40]); // block
        c.extend_from_slice(&[0x03, 0x40]); // loop
        emit_local_get(&mut c, 6);
        emit_i32_const(&mut c, 36);
        c.push(0x4F); // k >= 36
        c.extend_from_slice(&[0x0D, 1]); // br_if 1

        // state = state * 1664525 + 1013904223
        emit_local_get(&mut c, 5);
        emit_i32_const(&mut c, 1664525);
        c.push(0x6C);
        emit_i32_const(&mut c, 1013904223);
        c.push(0x6A);
        emit_local_set(&mut c, 5);

        // nibble = (state >> 24) & 0xF
        emit_local_get(&mut c, 5);
        emit_i32_const(&mut c, 24);
        c.push(0x76); // i32.shr_u
        emit_i32_const(&mut c, 0x0F);
        c.push(0x71); // i32.and
        emit_local_set(&mut c, 7);

        // Dash positions: k == 8 || k == 13 || k == 18 || k == 23
        for (idx, &pos) in [8, 13, 18, 23].iter().enumerate() {
            emit_local_get(&mut c, 6);
            emit_i32_const(&mut c, pos);
            c.push(0x46);
            if idx > 0 {
                c.push(0x72);
            }
        }
        c.extend_from_slice(&[0x04, 0x40]); // if dash
        emit_i32_const(&mut c, UUID_ADDR);
        emit_local_get(&mut c, 6);
        c.push(0x6A);
        emit_i32_const(&mut c, b'-' as i32);
        emit_i32_store8(&mut c);
        c.push(0x05); // else
        // if k == 14 -> '4'
        emit_local_get(&mut c, 6);
        emit_i32_const(&mut c, 14);
        c.push(0x46);
        c.extend_from_slice(&[0x04, 0x40]);
        emit_i32_const(&mut c, UUID_ADDR);
        emit_local_get(&mut c, 6);
        c.push(0x6A);
        emit_i32_const(&mut c, b'4' as i32);
        emit_i32_store8(&mut c);
        c.push(0x05); // else
        // if k == 19 -> variant nibble (8 | (nibble & 3))
        emit_local_get(&mut c, 6);
        emit_i32_const(&mut c, 19);
        c.push(0x46);
        c.extend_from_slice(&[0x04, 0x40]);
        emit_i32_const(&mut c, UUID_ADDR);
        emit_local_get(&mut c, 6);
        c.push(0x6A);
        emit_i32_const(&mut c, HEX_ADDR);
        emit_local_get(&mut c, 7);
        emit_i32_const(&mut c, 3);
        c.push(0x71);
        emit_i32_const(&mut c, 8);
        c.push(0x72);
        c.push(0x6A);
        emit_i32_load8_u(&mut c);
        emit_i32_store8(&mut c);
        c.push(0x05); // else regular hex char
        emit_i32_const(&mut c, UUID_ADDR);
        emit_local_get(&mut c, 6);
        c.push(0x6A);
        emit_i32_const(&mut c, HEX_ADDR);
        emit_local_get(&mut c, 7);
        c.push(0x6A);
        emit_i32_load8_u(&mut c);
        emit_i32_store8(&mut c);
        c.push(0x0B); // end if k == 19
        c.push(0x0B); // end if k == 14
        c.push(0x0B); // end if dash

        // k += 1
        emit_local_get(&mut c, 6);
        emit_i32_const(&mut c, 1);
        c.push(0x6A);
        emit_local_set(&mut c, 6);
        c.extend_from_slice(&[0x0C, 0]); // br 0
        c.push(0x0B); // end loop
        c.push(0x0B); // end block

        // Persist updated PRNG state
        emit_i32_const(&mut c, PRNG_ADDR);
        emit_local_get(&mut c, 5);
        emit_i32_store(&mut c);

        // Assemble response JSON at SEARCH_OUT_ADDR using memcpy(func 0)
        let p_len = search_prefix.len() as i32;
        let m_len = search_mid.len() as i32;
        let s_len = search_suffix.len() as i32;
        let mut cursor = SEARCH_OUT_ADDR;

        // prefix
        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, SEARCH_PREFIX_ADDR);
        emit_i32_const(&mut c, p_len);
        emit_call(&mut c, 0);
        cursor += p_len;

        // uuid (subtitle)
        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, UUID_ADDR);
        emit_i32_const(&mut c, 36);
        emit_call(&mut c, 0);
        cursor += 36;

        // mid
        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, SEARCH_MID_ADDR);
        emit_i32_const(&mut c, m_len);
        emit_call(&mut c, 0);
        cursor += m_len;

        // uuid (action_payload)
        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, UUID_ADDR);
        emit_i32_const(&mut c, 36);
        emit_call(&mut c, 0);
        cursor += 36;

        // suffix
        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, SEARCH_SUFFIX_ADDR);
        emit_i32_const(&mut c, s_len);
        emit_call(&mut c, 0);
        cursor += s_len;

        let total_len = (cursor - SEARCH_OUT_ADDR) as i64;
        emit_i64_const(&mut c, ((SEARCH_OUT_ADDR as i64) << 32) | total_len);
        encode_func_body(&[(6, VALTYPE_I32)], &c)
    };

    // Func 3: sl_execute(ptr=0, len=1) -> i64
    let func3 = {
        let mut c = Vec::new();
        let ep_len = exec_prefix.len() as i32;
        let es_len = exec_suffix.len() as i32;
        let mut cursor = EXEC_OUT_ADDR;

        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, EXEC_PREFIX_ADDR);
        emit_i32_const(&mut c, ep_len);
        emit_call(&mut c, 0);
        cursor += ep_len;

        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, UUID_ADDR);
        emit_i32_const(&mut c, 36);
        emit_call(&mut c, 0);
        cursor += 36;

        emit_i32_const(&mut c, cursor);
        emit_i32_const(&mut c, EXEC_SUFFIX_ADDR);
        emit_i32_const(&mut c, es_len);
        emit_call(&mut c, 0);
        cursor += es_len;

        let total_len = (cursor - EXEC_OUT_ADDR) as i64;
        emit_i64_const(&mut c, ((EXEC_OUT_ADDR as i64) << 32) | total_len);
        encode_func_body(&[], &c)
    };

    // Code section
    let mut code_sec = Vec::new();
    push_uleb128(&mut code_sec, 4);
    code_sec.extend_from_slice(&func0);
    code_sec.extend_from_slice(&func1);
    code_sec.extend_from_slice(&func2);
    code_sec.extend_from_slice(&func3);

    // Data section
    let bump_init = (ARENA_START as u32).to_le_bytes();
    let prng_init = 0x1357_9BDF_u32.to_le_bytes();
    let segments: &[(i32, &[u8])] = &[
        (HEX_ADDR, b"0123456789abcdef"),
        (EMPTY_ARR_ADDR, b"[]"),
        (UUID_ADDR, init_uuid.as_bytes()),
        (BUMP_PTR_ADDR, &bump_init),
        (PRNG_ADDR, &prng_init),
        (SEARCH_PREFIX_ADDR, search_prefix.as_bytes()),
        (SEARCH_MID_ADDR, search_mid.as_bytes()),
        (SEARCH_SUFFIX_ADDR, search_suffix.as_bytes()),
        (EXEC_PREFIX_ADDR, exec_prefix.as_bytes()),
        (EXEC_SUFFIX_ADDR, exec_suffix.as_bytes()),
    ];

    let mut data_sec = Vec::new();
    push_uleb128(&mut data_sec, segments.len() as u32);
    for &(offset, bytes) in segments {
        data_sec.push(0x00); // active segment for memory 0
        emit_i32_const(&mut data_sec, offset);
        data_sec.push(0x0B); // end expr
        push_uleb128(&mut data_sec, bytes.len() as u32);
        data_sec.extend_from_slice(bytes);
    }

    let mut wasm = Vec::new();
    wasm.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    push_section(&mut wasm, 1, &type_sec);
    push_section(&mut wasm, 3, &func_sec);
    push_section(&mut wasm, 5, &mem_sec);
    push_section(&mut wasm, 7, &export_sec);
    push_section(&mut wasm, 10, &code_sec);
    push_section(&mut wasm, 11, &data_sec);
    wasm
}

// ---------------------------------------------------------------------------
// Test Helpers (Infinite-Loop & Widget-Exporting WASM Modules)
// ---------------------------------------------------------------------------

/// Build a valid `.wasm` module whose `sl_search` contains an infinite loop,
/// used to verify `wasmi` Fuel circuit-breaker protection.
#[cfg(test)]
pub fn build_infinite_loop_wasm() -> Vec<u8> {
    let mut type_sec = Vec::new();
    push_uleb128(&mut type_sec, 2);
    // type 0: (i32) -> (i32)
    type_sec.extend_from_slice(&[0x60, 1, VALTYPE_I32, 1, VALTYPE_I32]);
    // type 1: (i32, i32) -> (i64)
    type_sec.extend_from_slice(&[0x60, 2, VALTYPE_I32, VALTYPE_I32, 1, VALTYPE_I64]);

    let func_sec = vec![2, 0, 1];
    let mem_sec = vec![1, 0x00, 1];

    let mut export_sec = Vec::new();
    push_uleb128(&mut export_sec, 3);
    push_str(&mut export_sec, "memory");
    export_sec.extend_from_slice(&[0x02, 0]);
    push_str(&mut export_sec, "sl_alloc");
    export_sec.extend_from_slice(&[0x00, 0]);
    push_str(&mut export_sec, "sl_search");
    export_sec.extend_from_slice(&[0x00, 1]);

    // sl_alloc: always return 0x1000
    let mut c0 = Vec::new();
    emit_i32_const(&mut c0, 0x1000);
    let f0 = encode_func_body(&[], &c0);

    // sl_search: infinite loop
    let mut c1 = Vec::new();
    c1.extend_from_slice(&[0x03, 0x40]); // loop
    c1.extend_from_slice(&[0x0C, 0]); // br 0
    c1.push(0x0B); // end loop
    emit_i64_const(&mut c1, 0);
    let f1 = encode_func_body(&[], &c1);

    let mut code_sec = Vec::new();
    push_uleb128(&mut code_sec, 2);
    code_sec.extend_from_slice(&f0);
    code_sec.extend_from_slice(&f1);

    let mut wasm = Vec::new();
    wasm.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    push_section(&mut wasm, 1, &type_sec);
    push_section(&mut wasm, 3, &func_sec);
    push_section(&mut wasm, 5, &mem_sec);
    push_section(&mut wasm, 7, &export_sec);
    push_section(&mut wasm, 10, &code_sec);
    wasm
}

/// Build a valid `.wasm` module that exports `sl_widgets() -> i64` returning a static `WidgetCard` JSON array.
#[cfg(test)]
pub fn build_widget_wasm(widget_json: &str) -> Vec<u8> {
    const WIDGET_ADDR: i32 = 0x0100;
    const EMPTY_ARR_ADDR: i32 = 0x0020;

    let mut type_sec = Vec::new();
    push_uleb128(&mut type_sec, 3);
    // type 0: (i32) -> (i32)
    type_sec.extend_from_slice(&[0x60, 1, VALTYPE_I32, 1, VALTYPE_I32]);
    // type 1: (i32, i32) -> (i64)
    type_sec.extend_from_slice(&[0x60, 2, VALTYPE_I32, VALTYPE_I32, 1, VALTYPE_I64]);
    // type 2: () -> (i64)
    type_sec.extend_from_slice(&[0x60, 0, 1, VALTYPE_I64]);

    let func_sec = vec![3, 0, 1, 2];
    let mem_sec = vec![1, 0x00, 1];

    let mut export_sec = Vec::new();
    push_uleb128(&mut export_sec, 4);
    push_str(&mut export_sec, "memory");
    export_sec.extend_from_slice(&[0x02, 0]);
    push_str(&mut export_sec, "sl_alloc");
    export_sec.extend_from_slice(&[0x00, 0]);
    push_str(&mut export_sec, "sl_search");
    export_sec.extend_from_slice(&[0x00, 1]);
    push_str(&mut export_sec, "sl_widgets");
    export_sec.extend_from_slice(&[0x00, 2]);

    let mut c0 = Vec::new();
    emit_i32_const(&mut c0, 0x1000);
    let f0 = encode_func_body(&[], &c0);

    let mut c1 = Vec::new();
    emit_i64_const(&mut c1, ((EMPTY_ARR_ADDR as i64) << 32) | 2);
    let f1 = encode_func_body(&[], &c1);

    let mut c2 = Vec::new();
    emit_i64_const(
        &mut c2,
        ((WIDGET_ADDR as i64) << 32) | (widget_json.len() as i64),
    );
    let f2 = encode_func_body(&[], &c2);

    let mut code_sec = Vec::new();
    push_uleb128(&mut code_sec, 3);
    code_sec.extend_from_slice(&f0);
    code_sec.extend_from_slice(&f1);
    code_sec.extend_from_slice(&f2);

    let mut data_sec = Vec::new();
    push_uleb128(&mut data_sec, 2);
    for &(offset, bytes) in &[
        (EMPTY_ARR_ADDR, b"[]".as_slice()),
        (WIDGET_ADDR, widget_json.as_bytes()),
    ] {
        data_sec.push(0x00);
        emit_i32_const(&mut data_sec, offset);
        data_sec.push(0x0B);
        push_uleb128(&mut data_sec, bytes.len() as u32);
        data_sec.extend_from_slice(bytes);
    }

    let mut wasm = Vec::new();
    wasm.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);
    push_section(&mut wasm, 1, &type_sec);
    push_section(&mut wasm, 3, &func_sec);
    push_section(&mut wasm, 5, &mem_sec);
    push_section(&mut wasm, 7, &export_sec);
    push_section(&mut wasm, 10, &code_sec);
    push_section(&mut wasm, 11, &data_sec);
    wasm
}
