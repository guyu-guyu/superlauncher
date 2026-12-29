//! Sandboxed third-party WASM plugin runtime powered by `wasmi` (SuperLauncher WASM ABI v1).
//!
//! ## ABI v1 Export Contract
//! Every external `.wasm` plugin module must export:
//! - `memory`: linear WebAssembly memory
//! - `sl_alloc(len: i32) -> i32`: allocate `len` bytes in linear memory for host input JSON
//! - `sl_search(ptr: i32, len: i32) -> i64`: receives `{"query":"..."}`, returns packed
//!   `(out_ptr << 32) | out_len` pointing to UTF-8 JSON `Vec<WasmSearchItem>`
//!
//! Optional exports:
//! - `sl_execute(ptr: i32, len: i32) -> i64`: receives `{"action_id":"...","payload":"..."}`,
//!   returns packed `(out_ptr << 32) | out_len` pointing to UTF-8 JSON `WasmActionResult`
//! - `sl_widgets() -> i64`: returns packed `(out_ptr << 32) | out_len` pointing to UTF-8 JSON
//!   `Vec<WidgetCard>`
//!
//! ## Sandbox Security
//! Every guest invocation is bounded by `wasmi` Fuel metering (`DEFAULT_WASM_FUEL_LIMIT` = 500,000
//! instructions). Infinite loops or runaway computations immediately trap with out-of-fuel without
//! stalling the host launcher.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use sl_protocol::{
    ExternalPluginManifest, PluginContext, PluginManifest, SearchAction, SearchItem,
    SearchItemKind, SlPlugin, WasmActionResult, WasmExecuteRequest, WasmSearchItem,
    WasmSearchRequest, WidgetCard, WidgetKind,
};
use wasmi::{Config, Engine, Instance, Linker, Memory, Module, Store, TypedFunc};

/// Default instruction fuel budget per WASM call (~500,000 instructions, < 2ms worst case).
pub const DEFAULT_WASM_FUEL_LIMIT: u64 = 500_000;

/// Maximum JSON payload exchanged across the WASM boundary (1 MiB).
const MAX_WASM_IO_BYTES: usize = 1024 * 1024;

/// Accent color for external WASM plugin search badges (violet `#A855F7`).
const WASM_PLUGIN_ACCENT: u32 = 0xA855F7;

struct WasmRuntime {
    store: Store<()>,
    memory: Memory,
    sl_alloc: TypedFunc<i32, i32>,
    sl_search: TypedFunc<(i32, i32), i64>,
    sl_execute: Option<TypedFunc<(i32, i32), i64>>,
    sl_widgets: Option<TypedFunc<(), i64>>,
}

impl WasmRuntime {
    fn instantiate(engine: &Engine, module: &Module, fuel_limit: u64) -> Result<Self> {
        let mut store = Store::new(engine, ());
        store
            .set_fuel(fuel_limit)
            .context("failed to configure wasmi fuel budget")?;
        let linker = Linker::<()>::new(engine);
        let instance: Instance = linker
            .instantiate_and_start(&mut store, module)
            .context("failed to instantiate WASM plugin module")?;

        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(|| anyhow!("WASM plugin missing required export `memory`"))?;
        let sl_alloc = instance
            .get_typed_func::<i32, i32>(&store, "sl_alloc")
            .context("WASM plugin missing required export `sl_alloc(i32) -> i32`")?;
        let sl_search = instance
            .get_typed_func::<(i32, i32), i64>(&store, "sl_search")
            .context("WASM plugin missing required export `sl_search(i32, i32) -> i64`")?;
        let sl_execute = instance
            .get_typed_func::<(i32, i32), i64>(&store, "sl_execute")
            .ok();
        let sl_widgets = instance.get_typed_func::<(), i64>(&store, "sl_widgets").ok();

        Ok(Self {
            store,
            memory,
            sl_alloc,
            sl_search,
            sl_execute,
            sl_widgets,
        })
    }

    fn write_guest_bytes(&mut self, bytes: &[u8], fuel_limit: u64) -> Result<(i32, i32)> {
        if bytes.len() > MAX_WASM_IO_BYTES {
            bail!(
                "input payload ({} bytes) exceeds WASM ABI limit",
                bytes.len()
            );
        }
        let len = i32::try_from(bytes.len()).context("payload length overflows i32")?;
        self.store.set_fuel(fuel_limit)?;
        let ptr = self
            .sl_alloc
            .call(&mut self.store, len)
            .context("WASM `sl_alloc` trapped")?;
        if ptr < 0 {
            bail!("WASM `sl_alloc` returned negative pointer {ptr}");
        }
        let start = ptr as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or_else(|| anyhow!("WASM `sl_alloc` pointer overflow"))?;
        let mem = self.memory.data_mut(&mut self.store);
        if end > mem.len() {
            bail!(
                "WASM `sl_alloc` returned out-of-bounds range {}..{} (memory size {})",
                start,
                end,
                mem.len()
            );
        }
        mem[start..end].copy_from_slice(bytes);
        Ok((ptr, len))
    }

    fn read_packed_utf8(&self, packed: i64) -> Result<String> {
        let bits = packed as u64;
        let out_ptr = (bits >> 32) as usize;
        let out_len = (bits & 0xFFFF_FFFF) as usize;
        if out_len == 0 {
            return Ok(String::new());
        }
        if out_len > MAX_WASM_IO_BYTES {
            bail!("WASM output ({out_len} bytes) exceeds ABI limit");
        }
        let end = out_ptr
            .checked_add(out_len)
            .ok_or_else(|| anyhow!("WASM output range overflow"))?;
        let mem = self.memory.data(&self.store);
        if end > mem.len() {
            bail!(
                "WASM output range {}..{} out of bounds (memory size {})",
                out_ptr,
                end,
                mem.len()
            );
        }
        let text = std::str::from_utf8(&mem[out_ptr..end])
            .context("WASM plugin returned non-UTF-8 output")?;
        Ok(text.to_string())
    }

    fn call_search(&mut self, query: &str, fuel_limit: u64) -> Result<Vec<WasmSearchItem>> {
        let req = serde_json::to_vec(&WasmSearchRequest {
            query: query.to_string(),
        })?;
        let (ptr, len) = self.write_guest_bytes(&req, fuel_limit)?;
        self.store.set_fuel(fuel_limit)?;
        let packed = self
            .sl_search
            .call(&mut self.store, (ptr, len))
            .context("WASM `sl_search` trapped (possible fuel exhaustion or runtime error)")?;
        let raw = self.read_packed_utf8(packed)?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let items: Vec<WasmSearchItem> =
            serde_json::from_str(&raw).context("failed to parse `sl_search` JSON output")?;
        Ok(items)
    }

    fn call_execute(
        &mut self,
        action_id: &str,
        payload: &str,
        fuel_limit: u64,
    ) -> Result<WasmActionResult> {
        let Some(func) = self.sl_execute else {
            return Ok(WasmActionResult::None);
        };
        let req = serde_json::to_vec(&WasmExecuteRequest {
            action_id: action_id.to_string(),
            payload: payload.to_string(),
        })?;
        let (ptr, len) = self.write_guest_bytes(&req, fuel_limit)?;
        self.store.set_fuel(fuel_limit)?;
        let packed = func
            .call(&mut self.store, (ptr, len))
            .context("WASM `sl_execute` trapped (possible fuel exhaustion or runtime error)")?;
        let raw = self.read_packed_utf8(packed)?;
        if raw.trim().is_empty() {
            return Ok(WasmActionResult::None);
        }
        let result: WasmActionResult =
            serde_json::from_str(&raw).context("failed to parse `sl_execute` JSON output")?;
        Ok(result)
    }

    fn call_widgets(&mut self, fuel_limit: u64) -> Result<Vec<WidgetCard>> {
        let Some(func) = self.sl_widgets else {
            return Ok(Vec::new());
        };
        self.store.set_fuel(fuel_limit)?;
        let packed = func
            .call(&mut self.store, ())
            .context("WASM `sl_widgets` trapped (possible fuel exhaustion or runtime error)")?;
        let raw = self.read_packed_utf8(packed)?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let cards: Vec<WidgetCard> =
            serde_json::from_str(&raw).context("failed to parse `sl_widgets` JSON output")?;
        Ok(cards)
    }
}

/// An external third-party WASM plugin wrapped as a first-class [`SlPlugin`].
pub struct WasmExternalPlugin {
    manifest: PluginManifest,
    wasm_path: PathBuf,
    wasm_size_bytes: u64,
    fuel_limit: u64,
    engine: Engine,
    module: Module,
    runtime: Mutex<Option<WasmRuntime>>,
}

impl WasmExternalPlugin {
    /// Load and validate a WASM plugin from an external plugin directory containing
    /// `plugin.toml` and its entry `.wasm` file.
    pub fn from_dir(plugin_dir: &Path) -> Result<Self> {
        let manifest_path = plugin_dir.join("plugin.toml");
        let raw_toml = std::fs::read_to_string(&manifest_path)
            .with_context(|| format!("failed to read {}", manifest_path.display()))?;
        let ext_manifest = ExternalPluginManifest::parse_toml(&raw_toml)
            .with_context(|| format!("failed to parse {}", manifest_path.display()))?;

        if ext_manifest.id.trim().is_empty() {
            bail!("plugin manifest in {} has empty id", plugin_dir.display());
        }

        let wasm_path = plugin_dir.join(&ext_manifest.entry);
        let wasm_bytes = std::fs::read(&wasm_path)
            .with_context(|| format!("failed to read WASM module {}", wasm_path.display()))?;
        let manifest = ext_manifest.into_plugin_manifest();

        Self::from_bytes(manifest, wasm_path, &wasm_bytes, DEFAULT_WASM_FUEL_LIMIT)
    }

    /// Compile and validate a WASM plugin directly from in-memory bytes (useful for tests).
    pub fn from_bytes(
        manifest: PluginManifest,
        wasm_path: PathBuf,
        wasm_bytes: &[u8],
        fuel_limit: u64,
    ) -> Result<Self> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, wasm_bytes)
            .with_context(|| format!("invalid WASM module for plugin '{}'", manifest.id))?;

        Ok(Self {
            manifest,
            wasm_path,
            wasm_size_bytes: wasm_bytes.len() as u64,
            fuel_limit,
            engine,
            module,
            runtime: Mutex::new(None),
        })
    }

    pub fn wasm_path(&self) -> &Path {
        &self.wasm_path
    }

    pub fn wasm_size_bytes(&self) -> u64 {
        self.wasm_size_bytes
    }

    pub fn fuel_limit(&self) -> u64 {
        self.fuel_limit
    }

    /// Direct fallible search invocation (useful for diagnostics and unit tests).
    pub fn try_search(&self, query: &str) -> Result<Vec<WasmSearchItem>> {
        let mut guard = self.runtime.lock().expect("wasm runtime lock poisoned");
        let rt = guard
            .as_mut()
            .ok_or_else(|| anyhow!("WASM plugin '{}' is not loaded", self.manifest.id))?;
        rt.call_search(query, self.fuel_limit)
    }

    /// Direct fallible widget invocation (useful for diagnostics and unit tests).
    pub fn try_widgets(&self) -> Result<Vec<WidgetCard>> {
        let mut guard = self.runtime.lock().expect("wasm runtime lock poisoned");
        let rt = guard
            .as_mut()
            .ok_or_else(|| anyhow!("WASM plugin '{}' is not loaded", self.manifest.id))?;
        rt.call_widgets(self.fuel_limit)
    }
}

impl SlPlugin for WasmExternalPlugin {
    fn manifest(&self) -> PluginManifest {
        self.manifest.clone()
    }

    fn on_load(&mut self, _ctx: &PluginContext) -> Result<()> {
        let rt = WasmRuntime::instantiate(&self.engine, &self.module, self.fuel_limit)?;
        *self.runtime.lock().expect("wasm runtime lock poisoned") = Some(rt);
        Ok(())
    }

    fn on_unload(&mut self) -> Result<()> {
        // Dropping `WasmRuntime` immediately releases WASM linear memory.
        *self.runtime.lock().expect("wasm runtime lock poisoned") = None;
        Ok(())
    }

    fn search(&self, query: &str) -> Vec<SearchItem> {
        let items = match self.try_search(query) {
            Ok(items) => items,
            Err(err) => {
                log::warn!("WASM plugin '{}' search failed: {err}", self.manifest.id);
                return Vec::new();
            }
        };

        let plugin_id = &self.manifest.id;
        items
            .into_iter()
            .map(|item| {
                let badge = item
                    .badge
                    .filter(|b| !b.trim().is_empty())
                    .unwrap_or_else(|| "W".to_string());
                SearchItem {
                    id: format!("wasm:{plugin_id}:{}", item.id),
                    title: item.title,
                    subtitle: item.subtitle,
                    kind: SearchItemKind::Plugin {
                        plugin_id: plugin_id.clone(),
                    },
                    score: item.score,
                    icon_path: None,
                    badge_text: badge,
                    accent_color: WASM_PLUGIN_ACCENT,
                    action: SearchAction::Custom {
                        plugin_id: plugin_id.clone(),
                        action_id: item.action_id,
                        payload: item.action_payload,
                    },
                }
            })
            .collect()
    }

    fn execute_action(&self, action_id: &str, payload: &str) -> Result<WasmActionResult> {
        let mut guard = self.runtime.lock().expect("wasm runtime lock poisoned");
        let rt = guard
            .as_mut()
            .ok_or_else(|| anyhow!("WASM plugin '{}' is not loaded", self.manifest.id))?;
        rt.call_execute(action_id, payload, self.fuel_limit)
    }

    fn widgets(&self) -> Vec<WidgetCard> {
        let cards = match self.try_widgets() {
            Ok(cards) => cards,
            Err(err) => {
                log::warn!("WASM plugin '{}' sl_widgets failed: {err}", self.manifest.id);
                return Vec::new();
            }
        };

        let plugin_id = &self.manifest.id;
        cards
            .into_iter()
            .map(|mut card| {
                card.id = format!("wasm:{plugin_id}:{}", card.id);
                card.kind = WidgetKind::Custom {
                    plugin_id: plugin_id.clone(),
                };
                card
            })
            .collect()
    }
}
