pub mod auto_backup;
pub mod autostart;
pub mod backup;
pub(crate) mod boot_observation;
pub mod hotkey;
pub mod lightweight;
pub mod listener;
pub mod logger;
pub mod manager;
#[cfg(target_os = "macos")]
pub mod network_watch;
pub mod notify;
pub(crate) mod owner_identity;
pub mod proxy_control;
pub mod proxy_view;
pub mod runstate;
pub(crate) mod runtime_bundle;
pub mod service;
pub(crate) mod sidecar;
pub mod sysopt;
pub mod timer;
pub mod tray;
pub mod validate;
pub mod win_uwp;

pub use self::{manager::CoreManager, timer::Timer};
pub use notify::{handle, notification};
