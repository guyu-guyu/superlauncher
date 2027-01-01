//! Pure lock-free keymap lookup table and stateful anti-stuck-key remapping state machine.
//!
//! Supports exact Left/Right modifier matching and injection, single-key remaps of
//! modifier keys (e.g. `Alt (Right) -> Esc`, `Caps Lock -> Ctrl (Left)`, `Ctrl (Right) -> Caps Lock`),
//! combo remaps (`Alt (Left) + H -> Left`, `F1 -> Alt (Left) + Shift (Left) + A`),
//! `VK_DUMMY` Alt-menu suppression, paired `KEYUP`, fullscreen pause, scope filtering,
//! and anti-recursion magic.

use std::collections::HashMap;

use crate::model::{
    KeyCombo, KeyModifiers, KeymapConfig, ModifierSide, RuleScope, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
};

/// Exclusive `dwExtraInfo` magic (`"SLKM"`) attached to every `SendInput` event
/// emitted by this plugin so `WH_KEYBOARD_LL` immediately passes them through.
pub const INJECTED_EXTRA_INFO: usize = 0x534C_4B4D;

/// Unassigned dummy virtual key injected before releasing Alt/Win during a combo
/// remap so Windows does not activate the window menu bar or Start menu.
pub const VK_DUMMY: u16 = 0xFF;

/// A validated, ready-to-match rule stored inside [`CompiledKeymapTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledRule {
    pub from: KeyCombo,
    pub to: KeyCombo,
    pub scope: RuleScope,
}

/// Immutable snapshot stored behind `Arc<ArcSwap<CompiledKeymapTable>>` for
/// microsecond lock-free reads inside the low-level keyboard hook.
#[derive(Debug, Clone, Default)]
pub struct CompiledKeymapTable {
    pub pause_in_fullscreen_games: bool,
    pub combo_rules: Vec<CompiledRule>,
    pub single_rules: Vec<CompiledRule>,
}

impl CompiledKeymapTable {
    pub fn compile(cfg: &KeymapConfig) -> Self {
        let mut combo_rules = Vec::new();
        let mut single_rules = Vec::new();

        for rule in &cfg.rules {
            if !rule.enabled {
                continue;
            }
            let (Ok(from), Ok(to)) = (KeyCombo::parse(&rule.from), KeyCombo::parse(&rule.to)) else {
                continue;
            };
            let compiled = CompiledRule {
                from,
                to,
                scope: rule.scope.clone(),
            };
            if from.modifiers.any() {
                combo_rules.push(compiled);
            } else {
                single_rules.push(compiled);
            }
        }

        Self {
            pause_in_fullscreen_games: cfg.pause_in_fullscreen_games,
            combo_rules,
            single_rules,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.combo_rules.is_empty() && self.single_rules.is_empty()
    }
}

/// A synthetic keyboard event to emit via `SendInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InjectedKey {
    pub vk: u16,
    pub is_key_up: bool,
}

/// Decision returned by [`KeymapEngineState::process_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    /// Let the original key event continue to the next hook / OS.
    PassThrough,
    /// Suppress the original key event and inject these synthetic events instead.
    SuppressAndInject(Vec<InjectedKey>),
}

#[derive(Debug, Clone)]
struct ActiveRemap {
    to: KeyCombo,
    /// Target modifiers that we synthetically pressed and must release on KEYUP.
    added_target_mods: Vec<u16>,
}

/// Stateful key-tracking state machine owned exclusively by the keyboard hook thread.
#[derive(Debug, Default)]
pub struct KeymapEngineState {
    lctrl: bool,
    rctrl: bool,
    lalt: bool,
    ralt: bool,
    lshift: bool,
    rshift: bool,
    lwin: bool,
    rwin: bool,
    /// Modifiers for which we synthetically injected `KEYEVENTF_KEYUP` during a combo
    /// remap while the user may still be physically holding the key.
    lifted_lctrl: bool,
    lifted_rctrl: bool,
    lifted_lalt: bool,
    lifted_ralt: bool,
    lifted_lshift: bool,
    lifted_rshift: bool,
    lifted_lwin: bool,
    lifted_rwin: bool,
    active_remaps: HashMap<u16, ActiveRemap>,
}

impl KeymapEngineState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Reconcile internally tracked physical modifiers against OS async key state.
    ///
    /// When Windows switches to the secure desktop (e.g. `Win + L` lock screen,
    /// `Ctrl + Alt + Del`, UAC) or focuses an elevated window (UIPI), `WH_KEYBOARD_LL`
    /// never receives the modifier's `KEYUP`. Any tracked modifier that we did NOT
    /// synthetically lift ourselves and that the OS now reports as up is stale and
    /// must be cleared so subsequent combo rules (such as `Alt + H -> Left`) still match.
    pub fn reconcile_modifiers<F>(&mut self, is_os_key_down: F)
    where
        F: Fn(u16) -> bool,
    {
        let check = |held: &mut bool, lifted: bool, vk: u16| {
            if *held && !lifted && !is_os_key_down(vk) {
                *held = false;
            }
        };
        check(&mut self.lctrl, self.lifted_lctrl, VK_LCONTROL);
        check(&mut self.rctrl, self.lifted_rctrl, VK_RCONTROL);
        check(&mut self.lalt, self.lifted_lalt, VK_LMENU);
        check(&mut self.ralt, self.lifted_ralt, VK_RMENU);
        check(&mut self.lshift, self.lifted_lshift, VK_LSHIFT);
        check(&mut self.rshift, self.lifted_rshift, VK_RSHIFT);
        check(&mut self.lwin, self.lifted_lwin, VK_LWIN);
        check(&mut self.rwin, self.lifted_rwin, VK_RWIN);
    }

    fn any_physical_modifier_held(&self) -> bool {
        self.lctrl
            || self.rctrl
            || self.lalt
            || self.ralt
            || self.lshift
            || self.rshift
            || self.lwin
            || self.rwin
    }

    fn update_physical_modifier(&mut self, vk: u16, is_key_up: bool) {
        let down = !is_key_up;
        match vk {
            VK_LCONTROL => {
                self.lctrl = down;
                self.lifted_lctrl = false;
            }
            VK_RCONTROL => {
                self.rctrl = down;
                self.lifted_rctrl = false;
            }
            VK_LMENU => {
                self.lalt = down;
                self.lifted_lalt = false;
            }
            VK_RMENU => {
                self.ralt = down;
                self.lifted_ralt = false;
            }
            VK_LSHIFT => {
                self.lshift = down;
                self.lifted_lshift = false;
            }
            VK_RSHIFT => {
                self.rshift = down;
                self.lifted_rshift = false;
            }
            VK_LWIN => {
                self.lwin = down;
                self.lifted_lwin = false;
            }
            VK_RWIN => {
                self.rwin = down;
                self.lifted_rwin = false;
            }
            _ => {}
        }
    }

    fn mark_modifier_lifted(&mut self, vk: u16) {
        match vk {
            VK_LCONTROL => self.lifted_lctrl = true,
            VK_RCONTROL => self.lifted_rctrl = true,
            VK_LMENU => self.lifted_lalt = true,
            VK_RMENU => self.lifted_ralt = true,
            VK_LSHIFT => self.lifted_lshift = true,
            VK_RSHIFT => self.lifted_rshift = true,
            VK_LWIN => self.lifted_lwin = true,
            VK_RWIN => self.lifted_rwin = true,
            _ => {}
        }
    }

    /// Process one keyboard event and decide whether to pass through or suppress+inject.
    pub fn process_key(
        &mut self,
        vk: u16,
        is_key_up: bool,
        extra_info: usize,
        fg_exe: &str,
        fg_fullscreen: bool,
        table: &CompiledKeymapTable,
    ) -> HookDecision {
        // 1. Anti-recursion: never re-process our own `SendInput` events.
        if extra_info == INJECTED_EXTRA_INFO {
            return HookDecision::PassThrough;
        }

        // 2. Always release any active remap on KEYUP (even if fullscreen/scope changed mid-press)
        //    so keys NEVER get stuck!
        if is_key_up {
            self.update_physical_modifier(vk, true);
            if let Some(active) = self.active_remaps.remove(&vk) {
                let mut events = Vec::with_capacity(6);
                events.push(InjectedKey {
                    vk: active.to.vk,
                    is_key_up: true,
                });
                for &m_vk in active.added_target_mods.iter().rev() {
                    events.push(InjectedKey {
                        vk: m_vk,
                        is_key_up: true,
                    });
                }
                return HookDecision::SuppressAndInject(events);
            }
            return HookDecision::PassThrough;
        }

        // 3. Fullscreen game pause check.
        if table.pause_in_fullscreen_games && fg_fullscreen {
            self.update_physical_modifier(vk, false);
            return HookDecision::PassThrough;
        }

        if table.is_empty() {
            self.update_physical_modifier(vk, false);
            return HookDecision::PassThrough;
        }

        // 4. Key repeat while already remapped: inject target KEYDOWN directly.
        if let Some(active) = self.active_remaps.get(&vk) {
            return HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: active.to.vk,
                is_key_up: false,
            }]);
        }

        // 5. Match combo rules first (higher specificity) using currently held physical modifiers.
        if self.any_physical_modifier_held() {
            if let Some(rule) = table.combo_rules.iter().find(|r| {
                r.from.vk == vk
                    && r.from.modifiers.matches_physical(
                        self.lctrl,
                        self.rctrl,
                        self.lalt,
                        self.ralt,
                        self.lshift,
                        self.rshift,
                        self.lwin,
                        self.rwin,
                    )
                    && r.scope.matches(fg_exe)
            }) {
                return self.activate_remap(vk, rule.to, rule.from.modifiers);
            }
        }

        // 6. Match single-key rules (including standalone Left/Right modifier keys like
        //    `Alt (Right) -> Esc` or `Ctrl (Right) -> Caps Lock`).
        if let Some(rule) = table
            .single_rules
            .iter()
            .find(|r| r.from.vk == vk && r.scope.matches(fg_exe))
        {
            // Do NOT mark this key as a held physical modifier since it's being remapped away.
            return self.activate_remap(vk, rule.to, KeyModifiers::NONE);
        }

        // 7. Unmatched key: update physical modifier tracking and pass through.
        self.update_physical_modifier(vk, false);
        HookDecision::PassThrough
    }

    fn activate_remap(
        &mut self,
        src_vk: u16,
        to: KeyCombo,
        active_src_mods: KeyModifiers,
    ) -> HookDecision {
        let mut events = Vec::with_capacity(8);
        let mut suppressed_source_mods = Vec::new();
        let mut added_target_mods = Vec::new();

        // Lift source modifiers that are currently held and not wanted in target.
        if active_src_mods.ctrl.is_some() && to.modifiers.ctrl.is_none() {
            if self.lctrl {
                suppressed_source_mods.push(VK_LCONTROL);
            }
            if self.rctrl {
                suppressed_source_mods.push(VK_RCONTROL);
            }
        }
        if active_src_mods.alt.is_some() && to.modifiers.alt.is_none() {
            if self.lalt {
                suppressed_source_mods.push(VK_LMENU);
            }
            if self.ralt {
                suppressed_source_mods.push(VK_RMENU);
            }
        }
        if active_src_mods.shift.is_some() && to.modifiers.shift.is_none() {
            if self.lshift {
                suppressed_source_mods.push(VK_LSHIFT);
            }
            if self.rshift {
                suppressed_source_mods.push(VK_RSHIFT);
            }
        }
        if active_src_mods.win.is_some() && to.modifiers.win.is_none() {
            if self.lwin {
                suppressed_source_mods.push(VK_LWIN);
            }
            if self.rwin {
                suppressed_source_mods.push(VK_RWIN);
            }
        }

        // If lifting Alt or Win, inject VK_DUMMY down+up first so Windows won't focus
        // the application menu bar or pop the Start menu.
        let lifting_alt_or_win = suppressed_source_mods
            .iter()
            .any(|&m| matches!(m, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN));
        if lifting_alt_or_win {
            events.push(InjectedKey {
                vk: VK_DUMMY,
                is_key_up: false,
            });
            events.push(InjectedKey {
                vk: VK_DUMMY,
                is_key_up: true,
            });
        }

        for &m_vk in &suppressed_source_mods {
            self.mark_modifier_lifted(m_vk);
            events.push(InjectedKey {
                vk: m_vk,
                is_key_up: true,
            });
        }

        // Press target modifiers that are not already satisfied by source modifiers.
        if let Some(side) = to.modifiers.ctrl {
            if active_src_mods.ctrl.is_none() {
                added_target_mods.push(match side {
                    ModifierSide::Right => VK_RCONTROL,
                    ModifierSide::Left | ModifierSide::Any => VK_LCONTROL,
                });
            }
        }
        if let Some(side) = to.modifiers.alt {
            if active_src_mods.alt.is_none() {
                added_target_mods.push(match side {
                    ModifierSide::Right => VK_RMENU,
                    ModifierSide::Left | ModifierSide::Any => VK_LMENU,
                });
            }
        }
        if let Some(side) = to.modifiers.shift {
            if active_src_mods.shift.is_none() {
                added_target_mods.push(match side {
                    ModifierSide::Right => VK_RSHIFT,
                    ModifierSide::Left | ModifierSide::Any => VK_LSHIFT,
                });
            }
        }
        if let Some(side) = to.modifiers.win {
            if active_src_mods.win.is_none() {
                added_target_mods.push(match side {
                    ModifierSide::Right => VK_RWIN,
                    ModifierSide::Left | ModifierSide::Any => VK_LWIN,
                });
            }
        }

        for &m_vk in &added_target_mods {
            events.push(InjectedKey {
                vk: m_vk,
                is_key_up: false,
            });
        }

        events.push(InjectedKey {
            vk: to.vk,
            is_key_up: false,
        });

        self.active_remaps.insert(
            src_vk,
            ActiveRemap {
                to,
                added_target_mods,
            },
        );

        HookDecision::SuppressAndInject(events)
    }
}
