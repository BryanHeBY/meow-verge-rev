//! The Meow core is pinned and shipped with the application release.

use anyhow::{Result, bail};

#[derive(Debug, serde::Serialize, specta::Type)]
pub struct CoreUpgradeReport {
    pub upgraded: bool,
}

pub fn upgrade_core(_force: bool) -> Result<CoreUpgradeReport> {
    bail!("Update Meow Verge Rev to update its bundled Meow core")
}
