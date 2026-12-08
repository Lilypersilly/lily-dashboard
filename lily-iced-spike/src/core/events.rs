#![allow(dead_code)]

use crate::core::layout::LayoutSpec;

#[derive(Clone, Debug, PartialEq)]
pub enum CoreEvent {
    ThemeChanged,
    WallpaperChanged,
    MonitorChanged,
    LockerLocked,
    DrawerToggled(bool),
    StyleReloaded,
    LayoutChanged,
    LayoutModeChanged(String),
    TabChanged(String),
    SidebarBadgeChanged {
        tab_id: String,
        badge: Option<String>,
    },
    PlaySound(String),
    ReloadRequested,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BusEvent {
    Core(CoreEvent),
    Custom { topic: String, payload: String },
}

/// Elm-friendly event queue: tabs publish events during `update()`, and the shell
/// drains and fans them out deterministically across all modules without `Rc<RefCell>`
/// callback re-entrancy hazards.
#[derive(Default, Debug)]
pub struct EventBus {
    pending: Vec<BusEvent>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&mut self, event: CoreEvent) {
        self.pending.push(BusEvent::Core(event));
    }

    pub fn publish_custom(&mut self, topic: impl Into<String>, payload: impl Into<String>) {
        self.pending.push(BusEvent::Custom {
            topic: topic.into(),
            payload: payload.into(),
        });
    }

    pub fn drain(&mut self) -> Vec<BusEvent> {
        std::mem::take(&mut self.pending)
    }
}

/// Optional layout event helper signature kept lightweight.
pub type _LayoutSpecRef = LayoutSpec;
