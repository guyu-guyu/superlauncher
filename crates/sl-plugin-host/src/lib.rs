//! Unified plugin host managing official, native, and sandboxed external WASM
//! `SlPlugin` lifecycles, per-plugin TOML persistence
//! (`%AppData%\SuperLauncher\plugins\<id>.toml`), hot configuration reload,
//! external directory hot-scanning, and safe shutdown.
//!
//! Strictly zero `gpui` dependency.

pub mod demo_wasm;
pub mod wasm;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use directories::ProjectDirs;
use sl_protocol::{
    PluginContext, PluginManifest, SearchItem, SettingField, SlPlugin, WasmActionResult, WidgetCard,
};

pub use demo_wasm::{DEMO_WASM_PLUGIN_ID, DEMO_WASM_PLUGIN_TOML, build_demo_uuid_wasm};
pub use wasm::{DEFAULT_WASM_FUEL_LIMIT, WasmExternalPlugin};

/// Origin metadata for a registered plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSource {
    BuiltIn,
    ExternalWasm {
        plugin_dir: PathBuf,
        wasm_path: PathBuf,
        wasm_size_bytes: u64,
        fuel_limit: u64,
    },
}

/// Summary returned by [`PluginHost::scan_and_load_external_plugins`].
#[derive(Debug, Clone, Default)]
pub struct ExternalScanReport {
    pub external_dir: PathBuf,
    pub discovered: usize,
    pub newly_loaded: Vec<String>,
    pub reloaded: Vec<String>,
    pub removed: Vec<String>,
    pub errors: Vec<String>,
}

/// Snapshot of a registered plugin's metadata and live lifecycle state.
#[derive(Debug, Clone)]
pub struct PluginStatus {
    pub id: String,
    pub manifest: PluginManifest,
    pub enabled: bool,
    pub loaded: bool,
    pub config_path: PathBuf,
    pub settings_schema: Vec<SettingField>,
    pub source: PluginSource,
}

impl PluginStatus {
    pub fn is_external(&self) -> bool {
        matches!(self.source, PluginSource::ExternalWasm { .. })
    }
}

struct RegisteredPlugin {
    id: String,
    manifest: PluginManifest,
    plugin: Box<dyn SlPlugin>,
    enabled: bool,
    loaded: bool,
    config: toml::Table,
    config_path: PathBuf,
    source: PluginSource,
}

struct HostInner {
    data_dir: PathBuf,
    plugins_dir: PathBuf,
    plugins: Vec<RegisteredPlugin>,
}

/// Central runtime host for all registered [`SlPlugin`] instances.
pub struct PluginHost {
    inner: Mutex<HostInner>,
}

impl PluginHost {
    /// Create a plugin host using the default SuperLauncher directories
    /// (`%AppData%\SuperLauncher` and `%AppData%\SuperLauncher\plugins`).
    pub fn new() -> Self {
        let data_dir = Self::default_data_dir();
        let plugins_dir = data_dir.join("plugins");
        Self::with_dirs(data_dir, plugins_dir)
    }

    /// Create a plugin host with explicit data and plugin config directories (useful for tests).
    pub fn with_dirs(data_dir: PathBuf, plugins_dir: PathBuf) -> Self {
        Self {
            inner: Mutex::new(HostInner {
                data_dir,
                plugins_dir,
                plugins: Vec::new(),
            }),
        }
    }

    /// Return the default SuperLauncher config/data directory (`%AppData%\SuperLauncher`).
    pub fn default_data_dir() -> PathBuf {
        ProjectDirs::from("", "", "SuperLauncher")
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".superlauncher"))
    }

    /// Return the directory where per-plugin `<plugin_id>.toml` files are stored.
    pub fn plugins_dir(&self) -> PathBuf {
        self.inner
            .lock()
            .expect("plugin host lock poisoned")
            .plugins_dir
            .clone()
    }

    /// Return the external third-party WASM plugins directory
    /// (`%AppData%\SuperLauncher\plugins\external`).
    pub fn external_plugins_dir(&self) -> PathBuf {
        self.plugins_dir().join("external")
    }

    /// Register a plugin, load its persisted TOML config (if any), apply config,
    /// and call `on_load` **only** if `enabled == true`.
    pub fn register(&self, mut plugin: Box<dyn SlPlugin>, default_enabled: bool) -> Result<()> {
        let manifest = plugin.manifest();
        let id = manifest.id.clone();

        let mut inner = self.inner.lock().expect("plugin host lock poisoned");
        if inner.plugins.iter().any(|p| p.id == id) {
            return Err(anyhow!("plugin '{id}' is already registered"));
        }

        let config_path = inner.plugins_dir.join(format!("{id}.toml"));
        let mut config = load_plugin_toml(&config_path)?;

        let enabled = match config.get("enabled").and_then(toml::Value::as_bool) {
            Some(v) => v,
            None => {
                config.insert("enabled".into(), toml::Value::Boolean(default_enabled));
                default_enabled
            }
        };

        // Always sync persisted config into the plugin before loading so `on_load` sees live settings.
        if let Err(err) = plugin.on_config_changed(&config) {
            log::warn!("Plugin '{id}' initial on_config_changed failed: {err}");
        }

        let mut loaded = false;
        if enabled {
            let ctx = PluginContext {
                data_dir: inner.data_dir.join("plugin-data").join(&id),
            };
            plugin
                .on_load(&ctx)
                .with_context(|| format!("failed to load plugin '{id}'"))?;
            loaded = true;
        }

        inner.plugins.push(RegisteredPlugin {
            id,
            manifest,
            plugin,
            enabled,
            loaded,
            config,
            config_path,
            source: PluginSource::BuiltIn,
        });

        Ok(())
    }

    /// Scan `%AppData%\SuperLauncher\plugins\external\` and hot-load / hot-reload all valid
    /// external WASM plugins (`plugin.toml` + `.wasm`), respecting persisted enable/disable flags
    /// and unloading any previously loaded external plugins whose directory was removed.
    pub fn scan_and_load_external_plugins(&self) -> Result<ExternalScanReport> {
        let external_dir = self.external_plugins_dir();
        let mut report = ExternalScanReport {
            external_dir: external_dir.clone(),
            ..Default::default()
        };

        let mut candidate_dirs = Vec::new();
        if external_dir.exists() {
            let entries = std::fs::read_dir(&external_dir).with_context(|| {
                format!(
                    "failed to read external plugins directory {}",
                    external_dir.display()
                )
            })?;
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(err) => {
                        report
                            .errors
                            .push(format!("read_dir entry error: {err}"));
                        continue;
                    }
                };
                let path = entry.path();
                if path.is_dir() && path.join("plugin.toml").exists() {
                    candidate_dirs.push(path);
                }
            }
            candidate_dirs.sort();
        }

        // Compile WASM modules outside the host mutex so compilation never blocks searches.
        let mut compiled: Vec<(PathBuf, WasmExternalPlugin)> = Vec::new();
        for dir in candidate_dirs {
            report.discovered += 1;
            match WasmExternalPlugin::from_dir(&dir) {
                Ok(plugin) => compiled.push((dir, plugin)),
                Err(err) => {
                    let msg = format!("{}: {err:#}", dir.display());
                    log::warn!("Skipping external WASM plugin: {msg}");
                    report.errors.push(msg);
                }
            }
        }

        let seen_ids: HashSet<String> = compiled
            .iter()
            .map(|(_, p)| p.manifest().id)
            .collect();

        let mut inner = self.inner.lock().expect("plugin host lock poisoned");

        // Unload & remove external plugins that no longer exist on disk.
        let mut idx = 0;
        while idx < inner.plugins.len() {
            let should_remove = matches!(inner.plugins[idx].source, PluginSource::ExternalWasm { .. })
                && !seen_ids.contains(&inner.plugins[idx].id);
            if should_remove {
                let mut removed = inner.plugins.remove(idx);
                if removed.loaded {
                    let _ = removed.plugin.on_unload();
                }
                report.removed.push(removed.id);
            } else {
                idx += 1;
            }
        }

        // Register new external plugins or hot-reload existing ones.
        let data_dir = inner.data_dir.clone();
        let plugins_dir = inner.plugins_dir.clone();
        for (dir, mut wasm_plugin) in compiled {
            let manifest = wasm_plugin.manifest();
            let id = manifest.id.clone();
            let source = PluginSource::ExternalWasm {
                plugin_dir: dir,
                wasm_path: wasm_plugin.wasm_path().to_path_buf(),
                wasm_size_bytes: wasm_plugin.wasm_size_bytes(),
                fuel_limit: wasm_plugin.fuel_limit(),
            };

            if let Some(existing) = inner.plugins.iter_mut().find(|p| p.id == id) {
                if !matches!(existing.source, PluginSource::ExternalWasm { .. }) {
                    report.errors.push(format!(
                        "external plugin '{id}' conflicts with built-in plugin id"
                    ));
                    continue;
                }
                if existing.loaded {
                    let _ = existing.plugin.on_unload();
                    existing.loaded = false;
                }
                let mut loaded = false;
                if existing.enabled {
                    let ctx = PluginContext {
                        data_dir: data_dir.join("plugin-data").join(&id),
                    };
                    match wasm_plugin.on_load(&ctx) {
                        Ok(()) => loaded = true,
                        Err(err) => {
                            report
                                .errors
                                .push(format!("failed to reload '{id}': {err:#}"));
                            continue;
                        }
                    }
                }
                existing.manifest = manifest;
                existing.plugin = Box::new(wasm_plugin);
                existing.loaded = loaded;
                existing.source = source;
                report.reloaded.push(id);
            } else {
                let config_path = plugins_dir.join(format!("{id}.toml"));
                let mut config = match load_plugin_toml(&config_path) {
                    Ok(tbl) => tbl,
                    Err(err) => {
                        report
                            .errors
                            .push(format!("failed to load config for '{id}': {err:#}"));
                        toml::Table::new()
                    }
                };
                let enabled = match config.get("enabled").and_then(toml::Value::as_bool) {
                    Some(v) => v,
                    None => {
                        config.insert("enabled".into(), toml::Value::Boolean(true));
                        true
                    }
                };

                let mut loaded = false;
                if enabled {
                    let ctx = PluginContext {
                        data_dir: data_dir.join("plugin-data").join(&id),
                    };
                    match wasm_plugin.on_load(&ctx) {
                        Ok(()) => loaded = true,
                        Err(err) => {
                            report
                                .errors
                                .push(format!("failed to load '{id}': {err:#}"));
                            continue;
                        }
                    }
                }

                inner.plugins.push(RegisteredPlugin {
                    id: id.clone(),
                    manifest,
                    plugin: Box::new(wasm_plugin),
                    enabled,
                    loaded,
                    config,
                    config_path,
                    source,
                });
                report.newly_loaded.push(id);
            }
        }

        Ok(report)
    }

    /// Install the built-in runnable demo WASM plugin (`demo.uuid-tools`) into
    /// `<external_dir>/demo.uuid-tools/` and immediately hot-load it.
    pub fn install_demo_wasm_plugin(&self) -> Result<PathBuf> {
        let plugin_dir = self.external_plugins_dir().join(DEMO_WASM_PLUGIN_ID);
        std::fs::create_dir_all(&plugin_dir)
            .with_context(|| format!("failed to create {}", plugin_dir.display()))?;

        let toml_path = plugin_dir.join("plugin.toml");
        std::fs::write(&toml_path, DEMO_WASM_PLUGIN_TOML)
            .with_context(|| format!("failed to write {}", toml_path.display()))?;

        let wasm_path = plugin_dir.join("plugin.wasm");
        let wasm_bytes = build_demo_uuid_wasm();
        std::fs::write(&wasm_path, &wasm_bytes)
            .with_context(|| format!("failed to write {}", wasm_path.display()))?;

        self.scan_and_load_external_plugins()?;
        Ok(plugin_dir)
    }

    /// Execute a custom action on an enabled & loaded external WASM plugin (`sl_execute`).
    pub fn execute_wasm_action(
        &self,
        plugin_id: &str,
        action_id: &str,
        payload: &str,
    ) -> Result<WasmActionResult> {
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        let entry = inner
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| anyhow!("unknown plugin '{plugin_id}'"))?;
        if !entry.enabled || !entry.loaded {
            return Err(anyhow!("plugin '{plugin_id}' is not enabled"));
        }
        entry.plugin.execute_action(action_id, payload)
    }

    /// Collect optional lightweight [`WidgetCard`]s from all enabled & loaded plugins
    /// (such as external WASM plugins exporting `sl_widgets`).
    pub fn collect_external_widgets(&self) -> Vec<WidgetCard> {
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        let mut cards = Vec::new();
        for p in &inner.plugins {
            if p.enabled && p.loaded {
                cards.extend(p.plugin.widgets());
            }
        }
        cards
    }

    /// Enable or disable a plugin at runtime.
    ///
    /// - Enabling persists `enabled = true`, syncs config, and calls `on_load`.
    /// - Disabling persists `enabled = false` and immediately calls `on_unload`.
    pub fn set_enabled(&self, plugin_id: &str, enabled: bool) -> Result<()> {
        let mut inner = self.inner.lock().expect("plugin host lock poisoned");
        let data_dir = inner.data_dir.clone();
        let entry = inner
            .plugins
            .iter_mut()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| anyhow!("unknown plugin '{plugin_id}'"))?;

        entry
            .config
            .insert("enabled".into(), toml::Value::Boolean(enabled));
        save_plugin_toml(&entry.config_path, &entry.config)?;
        entry.enabled = enabled;

        if enabled && !entry.loaded {
            let ctx = PluginContext {
                data_dir: data_dir.join("plugin-data").join(&entry.id),
            };
            entry
                .plugin
                .on_config_changed(&entry.config)
                .with_context(|| format!("failed to apply config before loading '{plugin_id}'"))?;
            entry
                .plugin
                .on_load(&ctx)
                .with_context(|| format!("failed to load plugin '{plugin_id}'"))?;
            entry.loaded = true;
        } else if !enabled && entry.loaded {
            entry
                .plugin
                .on_unload()
                .with_context(|| format!("failed to unload plugin '{plugin_id}'"))?;
            entry.loaded = false;
        }

        Ok(())
    }

    /// Update a plugin's configuration table, persist it to `<plugin_id>.toml`,
    /// and invoke `on_config_changed` for live hot-reload.
    pub fn update_config(&self, plugin_id: &str, mut cfg: toml::Table) -> Result<()> {
        let mut inner = self.inner.lock().expect("plugin host lock poisoned");
        let entry = inner
            .plugins
            .iter_mut()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| anyhow!("unknown plugin '{plugin_id}'"))?;

        // Keep the authoritative `enabled` flag unless explicitly overridden.
        if !cfg.contains_key("enabled") {
            cfg.insert("enabled".into(), toml::Value::Boolean(entry.enabled));
        }

        save_plugin_toml(&entry.config_path, &cfg)?;
        entry.config = cfg;
        entry
            .plugin
            .on_config_changed(&entry.config)
            .with_context(|| format!("plugin '{plugin_id}' rejected updated config"))?;
        Ok(())
    }

    /// Return a cloned copy of a plugin's persisted configuration table.
    pub fn get_config(&self, plugin_id: &str) -> Option<toml::Table> {
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        inner
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| p.config.clone())
    }

    /// Check whether a plugin is currently enabled.
    pub fn is_enabled(&self, plugin_id: &str) -> bool {
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        inner
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .is_some_and(|p| p.enabled)
    }

    /// Check whether a plugin is currently loaded (`on_load` called and not unloaded).
    pub fn is_loaded(&self, plugin_id: &str) -> bool {
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        inner
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .is_some_and(|p| p.loaded)
    }

    /// List all registered plugins in registration order.
    pub fn list_plugins(&self) -> Vec<PluginStatus> {
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        inner
            .plugins
            .iter()
            .map(|p| PluginStatus {
                id: p.id.clone(),
                manifest: p.manifest.clone(),
                enabled: p.enabled,
                loaded: p.loaded,
                config_path: p.config_path.clone(),
                settings_schema: p.plugin.settings_schema(),
                source: p.source.clone(),
            })
            .collect()
    }

    /// List only external third-party WASM plugins in registration order.
    pub fn list_external_plugins(&self) -> Vec<PluginStatus> {
        self.list_plugins()
            .into_iter()
            .filter(PluginStatus::is_external)
            .collect()
    }

    /// Query all currently enabled & loaded plugins for main-panel search items.
    pub fn search(&self, query: &str) -> Vec<SearchItem> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        let inner = self.inner.lock().expect("plugin host lock poisoned");
        let mut results = Vec::new();
        for p in &inner.plugins {
            if p.enabled && p.loaded {
                results.extend(p.plugin.search(query));
            }
        }
        results
    }

    /// Forward a hotkey or explicit action trigger to an enabled & loaded plugin.
    pub fn trigger_hotkey(&self, plugin_id: &str, hotkey_id: &str) -> Result<()> {
        let mut inner = self.inner.lock().expect("plugin host lock poisoned");
        let entry = inner
            .plugins
            .iter_mut()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| anyhow!("unknown plugin '{plugin_id}'"))?;
        if !entry.enabled || !entry.loaded {
            return Err(anyhow!("plugin '{plugin_id}' is not enabled"));
        }
        entry.plugin.on_hotkey(hotkey_id)
    }

    /// Safely unload all active plugins on application exit.
    pub fn shutdown_all(&self) {
        let mut inner = self.inner.lock().expect("plugin host lock poisoned");
        for entry in &mut inner.plugins {
            if entry.loaded {
                if let Err(err) = entry.plugin.on_unload() {
                    log::warn!("Error unloading plugin '{}' during shutdown: {err}", entry.id);
                }
                entry.loaded = false;
            }
        }
    }
}

impl Default for PluginHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

fn load_plugin_toml(path: &Path) -> Result<toml::Table> {
    if !path.exists() {
        return Ok(toml::Table::new());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let table: toml::Table =
        toml::from_str(&raw).with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(table)
}

fn save_plugin_toml(path: &Path, table: &toml::Table) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let body = toml::to_string_pretty(table)?;
    std::fs::write(path, body).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use sl_protocol::{PluginKind, SearchAction, SearchItemKind};

    use super::*;

    struct DummyPlugin {
        id: String,
        loads: Arc<AtomicUsize>,
        unloads: Arc<AtomicUsize>,
        reloads: Arc<AtomicUsize>,
        hotkeys: Arc<AtomicUsize>,
    }

    impl SlPlugin for DummyPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                id: self.id.clone(),
                name: "Dummy".into(),
                version: "1.0.0".into(),
                kind: PluginKind::Headless,
                description: "Test plugin".into(),
                triggers: Vec::new(),
            }
        }

        fn on_load(&mut self, _ctx: &PluginContext) -> Result<()> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn on_unload(&mut self) -> Result<()> {
            self.unloads.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn on_config_changed(&mut self, _cfg: &toml::Table) -> Result<()> {
            self.reloads.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn on_hotkey(&mut self, _hotkey_id: &str) -> Result<()> {
            self.hotkeys.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn search(&self, query: &str) -> Vec<SearchItem> {
            if query.contains("dummy") {
                vec![SearchItem {
                    id: "dummy.item".into(),
                    title: "Dummy Action".into(),
                    subtitle: None,
                    kind: SearchItemKind::Plugin {
                        plugin_id: self.id.clone(),
                    },
                    score: 500,
                    icon_path: None,
                    badge_text: "DM".into(),
                    accent_color: 0x4F8CFF,
                    action: SearchAction::TriggerPlugin {
                        plugin_id: self.id.clone(),
                        query: query.to_string(),
                    },
                }]
            } else {
                Vec::new()
            }
        }
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("sl-plugin-host-{tag}-{nanos}"))
    }

    #[test]
    fn lifecycle_enable_disable_persist_and_shutdown() {
        let dir = temp_test_dir("lifecycle");
        let plugins_dir = dir.join("plugins");

        let loads = Arc::new(AtomicUsize::new(0));
        let unloads = Arc::new(AtomicUsize::new(0));
        let reloads = Arc::new(AtomicUsize::new(0));
        let hotkeys = Arc::new(AtomicUsize::new(0));

        let host = PluginHost::with_dirs(dir.clone(), plugins_dir.clone());
        host.register(
            Box::new(DummyPlugin {
                id: "test.dummy".into(),
                loads: Arc::clone(&loads),
                unloads: Arc::clone(&unloads),
                reloads: Arc::clone(&reloads),
                hotkeys: Arc::clone(&hotkeys),
            }),
            false,
        )
        .expect("register disabled plugin");

        // Disabled by default -> on_load NOT called, search returns empty
        assert!(!host.is_enabled("test.dummy"));
        assert!(!host.is_loaded("test.dummy"));
        assert_eq!(loads.load(Ordering::SeqCst), 0);
        assert!(host.search("dummy").is_empty());

        // Enable -> persists TOML, calls on_load, search works, hotkey works
        host.set_enabled("test.dummy", true).expect("enable");
        assert!(host.is_enabled("test.dummy"));
        assert!(host.is_loaded("test.dummy"));
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert_eq!(host.search("dummy").len(), 1);
        host.trigger_hotkey("test.dummy", "toggle").expect("hotkey");
        assert_eq!(hotkeys.load(Ordering::SeqCst), 1);

        // Update custom config -> persists and hot-reloads
        let mut cfg = toml::Table::new();
        cfg.insert("custom_key".into(), toml::Value::String("hello".into()));
        host.update_config("test.dummy", cfg)
            .expect("update config");
        assert!(plugins_dir.join("test.dummy.toml").exists());

        // Re-read persisted state with a fresh host -> auto-loads because enabled=true was persisted!
        let loads2 = Arc::new(AtomicUsize::new(0));
        let unloads2 = Arc::new(AtomicUsize::new(0));
        let reloads2 = Arc::new(AtomicUsize::new(0));
        let hotkeys2 = Arc::new(AtomicUsize::new(0));
        let host2 = PluginHost::with_dirs(dir.clone(), plugins_dir.clone());
        host2
            .register(
                Box::new(DummyPlugin {
                    id: "test.dummy".into(),
                    loads: Arc::clone(&loads2),
                    unloads: Arc::clone(&unloads2),
                    reloads: Arc::clone(&reloads2),
                    hotkeys: Arc::clone(&hotkeys2),
                }),
                false,
            )
            .expect("register from persisted toml");
        assert!(host2.is_enabled("test.dummy"));
        assert!(host2.is_loaded("test.dummy"));
        assert_eq!(loads2.load(Ordering::SeqCst), 1);
        assert_eq!(
            host2
                .get_config("test.dummy")
                .and_then(|t| t.get("custom_key").and_then(|v| v.as_str()).map(String::from)),
            Some("hello".into())
        );

        // Disable -> calls on_unload immediately
        host.set_enabled("test.dummy", false).expect("disable");
        assert!(!host.is_loaded("test.dummy"));
        assert_eq!(unloads.load(Ordering::SeqCst), 1);

        // Shutdown unloads active plugins on host2
        host2.shutdown_all();
        assert!(!host2.is_loaded("test.dummy"));
        assert_eq!(unloads2.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasm_demo_plugin_search_and_execute_copy_text() {
        let manifest = PluginManifest {
            id: DEMO_WASM_PLUGIN_ID.into(),
            name: "UUID Demo".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Headless,
            description: "Demo".into(),
            triggers: Vec::new(),
        };
        let wasm_bytes = build_demo_uuid_wasm();
        let mut plugin = WasmExternalPlugin::from_bytes(
            manifest,
            PathBuf::from("demo.wasm"),
            &wasm_bytes,
            DEFAULT_WASM_FUEL_LIMIT,
        )
        .expect("compile demo wasm");
        plugin
            .on_load(&PluginContext::default())
            .expect("instantiate demo wasm");

        // Unrelated query returns empty
        assert!(plugin.search("notepad").is_empty());

        // Matching queries ("uuid", "demo", "WASM") return dynamic RFC-4122 v4 UUIDs
        let res1 = plugin.search("uuid");
        assert_eq!(res1.len(), 1);
        let uuid1 = res1[0].subtitle.clone().expect("uuid subtitle");
        assert_eq!(uuid1.len(), 36);
        assert_eq!(&uuid1[14..15], "4");

        // Execute returns CopyText matching the generated UUID
        let exec = plugin
            .execute_action("copy_uuid", &uuid1)
            .expect("execute_action");
        assert_eq!(exec, WasmActionResult::CopyText { text: uuid1.clone() });

        // Subsequent search generates a different UUID
        let res2 = plugin.search("DEMO");
        assert_eq!(res2.len(), 1);
        let uuid2 = res2[0].subtitle.clone().expect("second uuid");
        assert_eq!(uuid2.len(), 36);
        assert_ne!(uuid1, uuid2);

        // Case-insensitive "WASM" also matches
        assert_eq!(plugin.search("WASM").len(), 1);

        plugin.on_unload().expect("unload");
    }

    #[test]
    fn wasm_infinite_loop_triggers_fuel_circuit_breaker() {
        let manifest = PluginManifest {
            id: "test.infinite-loop".into(),
            name: "Infinite Loop".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Headless,
            description: "Malicious loop test".into(),
            triggers: Vec::new(),
        };
        let wasm_bytes = demo_wasm::build_infinite_loop_wasm();
        let mut plugin = WasmExternalPlugin::from_bytes(
            manifest,
            PathBuf::from("loop.wasm"),
            &wasm_bytes,
            DEFAULT_WASM_FUEL_LIMIT,
        )
        .expect("compile loop wasm");
        plugin
            .on_load(&PluginContext::default())
            .expect("instantiate loop wasm");

        let started = std::time::Instant::now();
        let err = plugin
            .try_search("trigger")
            .expect_err("infinite loop must trap on fuel exhaustion");
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "fuel circuit breaker took too long: {elapsed:?}"
        );
        let msg = format!("{err:#}");
        assert!(
            msg.contains("sl_search") || msg.to_ascii_lowercase().contains("fuel"),
            "unexpected trap error: {msg}"
        );
        // SlPlugin::search swallows trap safely without panicking
        assert!(plugin.search("trigger").is_empty());
    }

    #[test]
    fn wasm_widgets_export_parsed_and_namespaced() {
        let widget_json = serde_json::to_string(&vec![WidgetCard {
            id: "status".into(),
            title: "Pomodoro".into(),
            subtitle: "24:15 remaining".into(),
            badge: Some("24:15".into()),
            status: sl_protocol::WidgetStatus::Running,
            elapsed_secs: 45,
            kind: sl_protocol::WidgetKind::Custom {
                plugin_id: "ignored".into(),
            },
        }])
        .unwrap();

        let manifest = PluginManifest {
            id: "ext.pomodoro".into(),
            name: "Pomodoro".into(),
            version: "0.1.0".into(),
            kind: PluginKind::Headless,
            description: "Widget test".into(),
            triggers: Vec::new(),
        };
        let wasm_bytes = demo_wasm::build_widget_wasm(&widget_json);
        let mut plugin = WasmExternalPlugin::from_bytes(
            manifest,
            PathBuf::from("widget.wasm"),
            &wasm_bytes,
            DEFAULT_WASM_FUEL_LIMIT,
        )
        .expect("compile widget wasm");
        plugin.on_load(&PluginContext::default()).expect("load");

        let cards = plugin.widgets();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "wasm:ext.pomodoro:status");
        assert_eq!(cards[0].title, "Pomodoro");
        assert_eq!(
            cards[0].kind,
            sl_protocol::WidgetKind::Custom {
                plugin_id: "ext.pomodoro".into()
            }
        );
    }

    #[test]
    fn install_demo_and_hot_scan_with_enable_disable_persistence() {
        let dir = temp_test_dir("wasm-hot-scan");
        let plugins_dir = dir.join("plugins");

        let host = PluginHost::with_dirs(dir.clone(), plugins_dir.clone());
        let installed_dir = host
            .install_demo_wasm_plugin()
            .expect("install demo wasm plugin");
        assert!(installed_dir.join("plugin.toml").exists());
        assert!(installed_dir.join("plugin.wasm").exists());

        let externals = host.list_external_plugins();
        assert_eq!(externals.len(), 1);
        assert_eq!(externals[0].id, DEMO_WASM_PLUGIN_ID);
        assert!(externals[0].enabled);
        assert!(externals[0].loaded);

        // Search and execute via unified PluginHost
        let items = host.search("demo");
        assert_eq!(items.len(), 1);
        match &items[0].action {
            SearchAction::Custom {
                plugin_id,
                action_id,
                payload,
            } => {
                assert_eq!(plugin_id, DEMO_WASM_PLUGIN_ID);
                let result = host
                    .execute_wasm_action(plugin_id, action_id, payload)
                    .expect("execute_wasm_action");
                assert_eq!(
                    result,
                    WasmActionResult::CopyText {
                        text: payload.clone()
                    }
                );
            }
            other => panic!("expected SearchAction::Custom, got {other:?}"),
        }

        // Hot rescan reloads cleanly
        let report = host
            .scan_and_load_external_plugins()
            .expect("hot rescan");
        assert_eq!(report.discovered, 1);
        assert_eq!(report.reloaded, vec![DEMO_WASM_PLUGIN_ID.to_string()]);
        assert!(report.errors.is_empty());

        // Disable persists and unloads
        host.set_enabled(DEMO_WASM_PLUGIN_ID, false)
            .expect("disable demo");
        assert!(!host.is_loaded(DEMO_WASM_PLUGIN_ID));
        assert!(host.search("demo").is_empty());

        // Fresh host respects persisted enabled=false during scan
        let host2 = PluginHost::with_dirs(dir.clone(), plugins_dir.clone());
        let report2 = host2
            .scan_and_load_external_plugins()
            .expect("scan on fresh host");
        assert_eq!(report2.newly_loaded, vec![DEMO_WASM_PLUGIN_ID.to_string()]);
        assert!(!host2.is_enabled(DEMO_WASM_PLUGIN_ID));
        assert!(!host2.is_loaded(DEMO_WASM_PLUGIN_ID));
        assert!(host2.search("demo").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
