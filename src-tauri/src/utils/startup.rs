use crate::utils::dirs;
use anyhow::{Context as _, Result};
use chrono::Local;
use std::{
    fs::OpenOptions,
    io::Write as _,
    path::{Path, PathBuf},
};

const STARTUP_LOG_FILE: &str = "startup.log";

pub(crate) fn record_error(detail: &str) -> Result<PathBuf> {
    eprintln!("[meow-verge-rev] startup failed: {detail}");
    let result = startup_log_path().and_then(|path| {
        append_error(&path, detail).with_context(|| format!("startup log {}", path.display()))?;
        Ok(path)
    });
    if let Err(log_error) = &result {
        eprintln!("[meow-verge-rev] failed to write startup log: {log_error:#}");
    }
    result
}

pub(crate) fn report_error(error: &anyhow::Error) {
    let detail = format!("{error:#}");
    let log_result = record_error(&detail);
    let message = match log_result {
        Ok(path) => format!(
            "MeowZ Verge Reg could not start.\n\n{detail}\n\nDiagnostic log:\n{}",
            path.display()
        ),
        Err(log_error) => {
            format!(
                "MeowZ Verge Reg could not start.\n\n{detail}\n\nThe diagnostic log could not be written:\n{log_error:#}"
            )
        }
    };

    show_error_dialog(&message);
}

#[cfg(target_os = "linux")]
fn show_error_dialog(message: &str) {
    use gtk::prelude::DialogExt as _;

    // rfd's GTK3 MessageDialog waits indefinitely if its GTK worker fails to initialize.
    if gtk::init().is_err() {
        return;
    }

    gtk::MessageDialog::builder()
        .message_type(gtk::MessageType::Error)
        .title("Clash Verge startup failed")
        .text(message)
        .buttons(gtk::ButtonsType::Ok)
        .build()
        .run();
}

#[cfg(not(target_os = "linux"))]
fn show_error_dialog(message: &str) {
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("MeowZ Verge Reg startup failed")
        .set_description(message)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

fn startup_log_path() -> Result<PathBuf> {
    Ok(dirs::preinit_app_data_dir()?.join("logs").join(STARTUP_LOG_FILE))
}

fn append_error(path: &Path, detail: &str) -> Result<()> {
    let parent = path.parent().context("startup log has no parent directory")?;
    std::fs::create_dir_all(parent).context("failed to create startup log directory")?;

    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).context("failed to open startup log")?;
    writeln!(
        file,
        "[{}] ERROR [Startup] {detail}",
        Local::now().format("%Y-%m-%d %H:%M:%S%.3f")
    )
    .context("failed to write startup log")?;
    file.flush().context("failed to flush startup log")?;
    Ok(())
}
