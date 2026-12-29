//! State container for the main panel's Custom Widget Slot.
//!
//! In M1 this container defaults to empty so the UI collapses the slot to 0px height.
//! M2 (active `>` Shell processes) and M3 (AI Agent Hook status cards) populate this store.

use std::collections::HashMap;

use sl_protocol::WidgetCard;

/// Manages live status widgets displayed beneath the main launcher grid.
#[derive(Debug, Default, Clone)]
pub struct WidgetStore {
    cards: HashMap<String, WidgetCard>,
}

impl WidgetStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when there are no active widgets (main panel collapses the slot).
    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    /// Insert or update a widget card by its `id`.
    pub fn upsert(&mut self, card: WidgetCard) {
        self.cards.insert(card.id.clone(), card);
    }

    /// Remove a widget card by `id`.
    pub fn remove(&mut self, id: &str) -> Option<WidgetCard> {
        self.cards.remove(id)
    }

    /// Return cards sorted by priority (`WaitingApproval` > `WaitingInput` > `Error` > `Running` > `Completed`),
    /// breaking ties by longest elapsed time first.
    pub fn sorted_cards(&self) -> Vec<WidgetCard> {
        let mut list: Vec<WidgetCard> = self.cards.values().cloned().collect();
        list.sort_by(|a, b| {
            a.status
                .cmp(&b.status)
                .then_with(|| b.elapsed_secs.cmp(&a.elapsed_secs))
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sl_protocol::{WidgetKind, WidgetStatus};

    #[test]
    fn defaults_empty_and_sorts_by_status_priority() {
        let mut store = WidgetStore::new();
        assert!(store.is_empty());

        store.upsert(WidgetCard {
            id: "shell-1".into(),
            title: "cargo build --release".into(),
            subtitle: "Compiling...".into(),
            badge: Some("PS".into()),
            status: WidgetStatus::Running,
            elapsed_secs: 14,
            kind: WidgetKind::ShellProcess {
                shell_name: "PS".into(),
                session_id: "s1".into(),
                command: "cargo build --release".into(),
            },
        });
        store.upsert(WidgetCard {
            id: "agent-claude".into(),
            title: "Claude Code".into(),
            subtitle: "api-server · npm test".into(),
            badge: Some("等待审批".into()),
            status: WidgetStatus::WaitingApproval,
            elapsed_secs: 5,
            kind: WidgetKind::AgentSession {
                project: "api-server".into(),
                pid: Some(1234),
                hwnd: None,
            },
        });

        let sorted = store.sorted_cards();
        assert_eq!(sorted.len(), 2);
        assert_eq!(sorted[0].id, "agent-claude");
        assert_eq!(sorted[1].id, "shell-1");
    }
}
