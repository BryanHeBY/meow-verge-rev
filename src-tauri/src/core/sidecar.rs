use crate::{config::IVerge, core::handle, utils::dirs};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};
use tauri_plugin_shell::{ShellExt as _, process::Command};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BundledRelease {
    pub tag: String,
    pub target: String,
    pub core_sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Selection {
    pub bundled_sha256: String,
    pub tag: String,
    pub binary_sha256: String,
}

pub(crate) fn bundled_release() -> Result<BundledRelease> {
    let path = dirs::app_resources_dir()?.join("meowz-release.json");
    serde_json::from_slice(&fs::read(path)?).context("invalid bundled MeowZ release record")
}

pub(crate) fn update_directory() -> Result<PathBuf> {
    Ok(dirs::app_home_dir()?.join("core-update"))
}

pub(crate) fn active_update() -> Option<Selection> {
    if tauri_plugin_clash_verge_sysinfo::is_current_app_handle_admin(handle::Handle::app_handle()) {
        return None;
    }
    let bundled = bundled_release().ok()?;
    let selection: Selection =
        serde_json::from_slice(&fs::read(update_directory().ok()?.join("active.json")).ok()?).ok()?;
    (selection.bundled_sha256 == bundled.core_sha256 && selection.binary().is_ok_and(|path| path.is_file()))
        .then_some(selection)
}

pub(crate) fn write_selection(selection: Option<&Selection>) -> Result<()> {
    let dir = update_directory()?;
    let active = dir.join("active.json");
    if let Some(selection) = selection {
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(staged.as_file_mut(), selection)?;
        staged.flush()?;
        staged.as_file().sync_all()?;
        staged.persist(active)?;
    } else if let Err(error) = fs::remove_file(active)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn sidecar_name() -> String {
    format!("{}{}", IVerge::MEOW_CORE, std::env::consts::EXE_SUFFIX)
}

impl Selection {
    pub(crate) fn binary(&self) -> Result<PathBuf> {
        anyhow::ensure!(
            self.binary_sha256.len() == 64 && self.binary_sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid MeowZ update digest"
        );
        Ok(update_directory()?.join(&self.binary_sha256).join(sidecar_name()))
    }
}

pub(crate) fn updated_binary(allow_update: bool) -> Option<PathBuf> {
    allow_update.then(active_update).flatten()?.binary().ok()
}

pub(crate) fn command(updated: Option<&Path>) -> Result<Command> {
    let app = handle::Handle::app_handle();
    if let Some(binary) = updated {
        Ok(app.shell().command(binary))
    } else {
        app.shell()
            .sidecar(IVerge::MEOW_CORE)
            .context("failed to resolve bundled MeowZ")
    }
}
