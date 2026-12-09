//! Ikona w zasobniku, powiadomienia i pilnowanie jednej kopii programu.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use std::sync::OnceLock;

pub enum Item {
    Text(String, bool, Action),
    Line,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Show,
    Quit,
    Toggle(uuid::Uuid, bool),
}
pub struct Hooks {
    pub menu: Box<dyn Fn() -> Vec<Item> + Send + Sync>,
    pub action: Box<dyn Fn(Action) + Send + Sync>,
    /// Windows się zamyka: ostatnia szansa na odłączenie dysków.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub end: Box<dyn Fn() + Send + Sync>,
}
static HOOKS: OnceLock<Hooks> = OnceLock::new();

fn act(a: Action) {
    if let Some(h) = HOOKS.get() {
        (h.action)(a)
    }
}
