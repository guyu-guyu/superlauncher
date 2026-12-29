//! Standalone Rust example implementing SuperLauncher WASM Plugin ABI v1.
//!
//! Build with:
//! ```powershell
//! rustup target add wasm32-unknown-unknown
//! cargo build --target wasm32-unknown-unknown --release
//! ```
//! Then copy `plugin.toml` and `target/wasm32-unknown-unknown/release/wasm_demo_plugin.wasm`
//! (renamed to `plugin.wasm`) into `%AppData%\SuperLauncher\plugins\external\example.uuid-tools\`.

use std::sync::atomic::{AtomicU32, Ordering};

static PRNG_STATE: AtomicU32 = AtomicU32::new(0x1357_9BDF);

/// Pack `(ptr, len)` into the ABI v1 `i64` return value.
fn pack_output(bytes: &[u8]) -> i64 {
    let boxed = bytes.to_vec().into_boxed_slice();
    let len = boxed.len() as u64;
    let ptr = Box::into_raw(boxed) as *const u8 as usize as u64;
    ((ptr << 32) | len) as i64
}

fn next_u32(mix: u32) -> u32 {
    let prev = PRNG_STATE.load(Ordering::Relaxed);
    let next = prev
        .wrapping_mul(1_664_525)
        .wrapping_add(1_013_904_223)
        ^ mix.wrapping_mul(0x9E37_79B1);
    PRNG_STATE.store(next, Ordering::Relaxed);
    next
}

fn generate_uuid_v4(seed: u32) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    for idx in 0..36 {
        match idx {
            8 | 13 | 18 | 23 => out.push('-'),
            14 => out.push('4'),
            19 => {
                let nibble = ((next_u32(seed) >> 24) & 0x3) as usize | 0x8;
                out.push(HEX[nibble] as char);
            }
            _ => {
                let nibble = ((next_u32(seed) >> 24) & 0xF) as usize;
                out.push(HEX[nibble] as char);
            }
        }
    }
    out
}

/// Required ABI v1 export: allocate `len` bytes in linear memory for host input JSON.
#[unsafe(no_mangle)]
pub extern "C" fn sl_alloc(len: i32) -> i32 {
    if len <= 0 {
        return 0;
    }
    let mut buf = Vec::<u8>::with_capacity(len as usize);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr as usize as i32
}

/// Required ABI v1 export: receives `{"query":"..."}` and returns `Vec<WasmSearchItem>` JSON.
#[unsafe(no_mangle)]
pub extern "C" fn sl_search(ptr: i32, len: i32) -> i64 {
    if ptr <= 0 || len <= 0 {
        return pack_output(b"[]");
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let input = core::str::from_utf8(slice).unwrap_or("");
    let lower = input.to_ascii_lowercase();

    if !lower.contains("uuid") && !lower.contains("demo") && !lower.contains("wasm") {
        return pack_output(b"[]");
    }

    let uuid = generate_uuid_v4(len as u32);
    let json = format!(
        r#"[{{"id":"example.uuid.v4","title":"生成随机 UUID","subtitle":"{uuid}","badge":"ID","score":920,"action_id":"copy_uuid","action_payload":"{uuid}"}}]"#
    );
    pack_output(json.as_bytes())
}

/// Optional ABI v1 export: receives `{"action_id":"...","payload":"..."}` and returns `WasmActionResult` JSON.
#[unsafe(no_mangle)]
pub extern "C" fn sl_execute(ptr: i32, len: i32) -> i64 {
    let slice = if ptr > 0 && len > 0 {
        unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) }
    } else {
        &[]
    };
    let input = core::str::from_utf8(slice).unwrap_or("");

    // Extract `"payload":"..."` without pulling in serde for tiny .wasm size.
    let payload = input
        .split("\"payload\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| generate_uuid_v4(len as u32));

    let json = format!(r#"{{"type":"copy_text","text":"{payload}"}}"#);
    pack_output(json.as_bytes())
}

// Optional ABI v1 export: mount lightweight cards into the main panel's Custom Widget Slot.
// #[unsafe(no_mangle)]
// pub extern "C" fn sl_widgets() -> i64 {
//     let json = r#"[{"id":"status","title":"UUID 工具箱","subtitle":"WASM 沙箱就绪","badge":"WASM","status":"Running","elapsed_secs":0,"kind":{"Custom":{"plugin_id":"example.uuid-tools"}}}]"#;
//     pack_output(json.as_bytes())
// }
