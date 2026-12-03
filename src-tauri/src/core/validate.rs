use anyhow::{Context as _, Result};
use serde::Serialize;
use std::{
    fmt,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io,
    mem::DropGuard,
    process::Stdio,
    sync::LazyLock,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tauri::Manager as _;
use tauri_plugin_shell::{ShellExt as _, process::Command as ShellCommand};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt as _},
    process::{Child, Command},
};
use tristr::alias::String;

use crate::config::Config;
use crate::core::{CoreManager, handle, manager::RunningMode, sidecar};
use crate::singleton;
use crate::utils::{dirs, help};
use clash_verge_logging::{Type, logging};

const SYNTAX_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const CORE_VALIDATION_TIMEOUT: Duration = Duration::from_secs(15);
const VALIDATION_OUTPUT_LIMIT: usize = 16 * 1024;
const VALIDATION_OUTPUT_HEAD: usize = 4 * 1024;
const VALIDATION_OUTPUT_TAIL: usize = VALIDATION_OUTPUT_LIMIT - VALIDATION_OUTPUT_HEAD;
const FATAL_MARKERS: [&[u8]; 4] = [b"FATA", b"fatal", b"Parse config error", b"level=fatal"];
const FATAL_MARKER_OVERLAP: usize = b"Parse config error".len() - 1;

static LAST_VALIDATED: LazyLock<parking_lot::Mutex<Option<u64>>> = LazyLock::new(|| parking_lot::Mutex::new(None));

async fn allow_updated_validation_core() -> bool {
    *CoreManager::global().get_running_mode() != RunningMode::Service
        && Config::verge().await.latest_arc().enable_tun_mode != Some(true)
}

fn validation_fingerprint(yaml: &str, updated: Option<&std::path::Path>) -> u64 {
    let mut hasher = DefaultHasher::new();
    yaml.hash(&mut hasher);
    let binary = updated.map(std::path::Path::to_path_buf).or_else(|| {
        handle::Handle::app_handle()
            .path()
            .resolve_external_bin(crate::config::IVerge::MEOW_CORE)
            .ok()
    });
    binary.hash(&mut hasher);
    // The test run reads geo databases from the app dir; a geo update must revalidate.
    let geo = dirs::app_home_dir().into_iter().flat_map(|dir| {
        super::runtime_bundle::GEO_ASSETS
            .iter()
            .map(move |asset| dir.join(asset))
    });
    for path in binary.into_iter().chain(geo) {
        match std::fs::metadata(&path) {
            Ok(meta) => {
                meta.len().hash(&mut hasher);
                meta.modified().ok().hash(&mut hasher);
            }
            Err(_) => 0u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

pub struct CoreConfigValidator {
    is_processing: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum ValidationErrorKind {
    FileMissing,
    FileRead,
    YamlSyntax,
    YamlMapping,
    ScriptSyntax,
    ScriptMissingMain,
    CoreRejected,
    ProcessTerminated,
    Timeout,
}

impl ValidationErrorKind {
    pub fn from_message(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();

        if lower.contains("file not found") {
            Self::FileMissing
        } else if lower.contains("failed to read") || lower.contains("无法读取") {
            Self::FileRead
        } else if lower.contains("script must contain a main function") {
            Self::ScriptMissingMain
        } else if lower.contains("script syntax error") {
            Self::ScriptSyntax
        } else if lower.contains("mapping values are not allowed")
            || lower.contains("failed to transform to yaml mapping")
            || lower.contains("failed to apply merge")
        {
            Self::YamlMapping
        } else if lower.contains("yaml syntax error") || lower.contains("did not find expected key") {
            Self::YamlSyntax
        } else if lower.contains("timeout") || lower.contains("超时") {
            Self::Timeout
        } else if lower.contains("terminated") || lower.contains("被终止") {
            Self::ProcessTerminated
        } else {
            Self::CoreRejected
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum ValidationSkipReason {
    Exiting,
    Debounced,
}

impl fmt::Display for ValidationSkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exiting => write!(f, "application is exiting"),
            Self::Debounced => write!(f, "debounced"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ValidationOutcome {
    Valid,
    Invalid { kind: ValidationErrorKind, message: String },
    Skipped { reason: ValidationSkipReason },
    Busy,
}

impl ValidationOutcome {
    pub fn invalid(kind: ValidationErrorKind, message: impl Into<String>) -> Self {
        Self::Invalid {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid_from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        Self::invalid(ValidationErrorKind::from_message(&message), message)
    }

    pub const fn is_valid(&self) -> bool {
        matches!(self, Self::Valid)
    }
}

impl fmt::Display for ValidationOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Valid => write!(f, "configuration is valid"),
            Self::Invalid { message, .. } => write!(f, "{message}"),
            Self::Skipped { reason } => write!(f, "Configuration validation skipped: {reason}"),
            Self::Busy => write!(f, "Configuration validation is already running"),
        }
    }
}

impl CoreConfigValidator {
    pub const fn new() -> Self {
        Self {
            is_processing: AtomicBool::new(false),
        }
    }

    pub fn try_start(&self) -> bool {
        !self.is_processing.swap(true, Ordering::AcqRel)
    }

    pub fn finish(&self) {
        self.is_processing.store(false, Ordering::Release)
    }
}

impl CoreConfigValidator {
    async fn is_script_file(path: &str) -> Result<bool> {
        if has_ext(path, "yaml") || has_ext(path, "yml") {
            return Ok(false);
        } else if has_ext(path, "js") {
            return Ok(true);
        }

        let content = match fs::read_to_string(path).await {
            Ok(content) => content,
            Err(err) => {
                logging!(warn, Type::Validate, "无法读取文件以检测类型: {}, 错误: {}", path, err);
                return Err(anyhow::anyhow!("Failed to read file to detect type: {}", err));
            }
        };

        let has_yaml_features = content.contains(": ")
            || content.contains("#")
            || content.contains("---")
            || content.lines().any(|line| line.trim().starts_with("- "));

        let has_js_features = content.contains("function ")
            || content.contains("const ")
            || content.contains("let ")
            || content.contains("var ")
            || content.contains("//")
            || content.contains("/*")
            || content.contains("*/")
            || content.contains("export ")
            || content.contains("import ");

        if has_yaml_features && !has_js_features {
            return Ok(false);
        } else if has_js_features && !has_yaml_features {
            return Ok(true);
        } else if has_yaml_features && has_js_features {
            if content.contains("function main")
                || content.contains("module.exports")
                || content.contains("export default")
            {
                return Ok(true);
            }

            let yaml_pattern_count = content.lines().filter(|line| line.contains(": ")).count();

            if yaml_pattern_count > 2 {
                return Ok(false);
            }
        }

        // Unknown files take the safer YAML validation path.
        logging!(debug, Type::Validate, "无法确定文件类型，默认当作YAML处理: {}", path);
        Ok(false)
    }

    async fn validate_file_syntax_outcome(config_path: &str) -> Result<ValidationOutcome> {
        logging!(info, Type::Validate, "开始检查文件: {}", config_path);

        let content = match fs::read_to_string(config_path).await {
            Ok(content) => content,
            Err(err) => {
                let error_msg: String = format!("Failed to read file: {err}").into();
                logging!(error, Type::Validate, "Failed to read file {config_path}: {err}");
                return Ok(ValidationOutcome::invalid_from_message(error_msg));
            }
        };
        logging!(info, Type::Validate, "进行YAML语法检查");
        match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&content) {
            Ok(_) => {
                logging!(info, Type::Validate, "YAML语法检查通过");
                Ok(ValidationOutcome::Valid)
            }
            Err(err) => {
                let error_msg: String = format!("YAML syntax error: {err}").into();
                logging!(error, Type::Validate, "YAML syntax error in {config_path}: {err}");
                Ok(ValidationOutcome::invalid_from_message(error_msg))
            }
        }
    }

    async fn validate_script_file_outcome(path: &str) -> Result<ValidationOutcome> {
        let content = match fs::read_to_string(path).await {
            Ok(content) => content,
            Err(err) => {
                let error_msg: String = format!("Failed to read script file: {err}").into();
                logging!(warn, Type::Validate, "Failed to read script file {path}: {err}");
                return Ok(ValidationOutcome::invalid_from_message(error_msg));
            }
        };

        logging!(debug, Type::Validate, "验证脚本文件: {}", path);
        let has_main =
            content.contains("function main") || content.contains("const main") || content.contains("let main");

        // Boa parsing is pure CPU; keep it off the async worker, with a timeout.
        let syntax = crate::process::AsyncHandler::spawn_blocking(move || {
            use boa_engine::{Context, Source};

            let mut context = Context::default();
            let _ = context.eval(Source::from_bytes(
                "var console = Object.freeze({log(...data){},info(...data){},error(...data){},debug(...data){}});",
            ));
            context
                .eval(Source::from_bytes(&content))
                .map(|_| ())
                .map_err(|err| err.to_string())
        });
        let result = match tokio::time::timeout(SYNTAX_CHECK_TIMEOUT, syntax).await {
            Ok(Ok(evaluated)) => evaluated,
            Ok(Err(join_err)) => Err(format!("syntax check task failed: {join_err}")),
            Err(_) => Err("syntax check timed out".to_owned()),
        };

        match result {
            Ok(()) => {
                logging!(debug, Type::Validate, "脚本语法验证通过: {}", path);

                if !has_main {
                    let error_msg = "Script must contain a main function";
                    logging!(warn, Type::Validate, "脚本缺少main函数: {}", path);
                    return Ok(ValidationOutcome::invalid_from_message(error_msg));
                }

                Ok(ValidationOutcome::Valid)
            }
            Err(err) => {
                let error_msg: String = format!("Script syntax error: {err}").into();
                logging!(warn, Type::Validate, "Script syntax error in {path}: {err}");
                Ok(ValidationOutcome::invalid_from_message(error_msg))
            }
        }
    }

    pub async fn validate_config_file_outcome(
        config_path: &str,
        is_merge_file: Option<bool>,
    ) -> Result<ValidationOutcome> {
        if handle::Handle::global().is_exiting() {
            logging!(info, Type::Core, "应用正在退出，跳过验证");
            return Ok(ValidationOutcome::Skipped {
                reason: ValidationSkipReason::Exiting,
            });
        }

        if !std::path::Path::new(config_path).exists() {
            let error_msg: String = format!("File not found: {config_path}").into();
            return Ok(ValidationOutcome::invalid_from_message(error_msg));
        }

        if is_merge_file.unwrap_or(false) {
            logging!(info, Type::Validate, "检测到Merge文件，仅进行语法检查: {}", config_path);
            return Self::validate_file_syntax_outcome(config_path).await;
        }

        crate::core::service::sync_runtime_geo_by_service().await;
        let is_script = match Self::is_script_file(config_path).await {
            Ok(result) => result,
            Err(err) => {
                logging!(warn, Type::Validate, "无法确定文件类型: {}, 错误: {}", config_path, err);
                return Self::validate_config_internal_outcome(config_path).await;
            }
        };

        if is_script {
            logging!(
                info,
                Type::Validate,
                "检测到脚本文件，使用JavaScript验证: {}",
                config_path
            );
            return Self::validate_script_file_outcome(config_path).await;
        }

        logging!(info, Type::Validate, "使用Clash内核验证配置文件: {}", config_path);
        Self::validate_config_internal_outcome(config_path).await
    }

    async fn validate_config_internal_outcome(config_path: &str) -> Result<ValidationOutcome> {
        if handle::Handle::global().is_exiting() {
            logging!(info, Type::Validate, "应用正在退出，跳过验证");
            return Ok(ValidationOutcome::Skipped {
                reason: ValidationSkipReason::Exiting,
            });
        }

        logging!(info, Type::Validate, "开始验证配置文件: {}", config_path);

        let updated = sidecar::updated_binary(allow_updated_validation_core().await);
        validate_with_command(sidecar::command(updated.as_deref())?, config_path).await
    }

    pub(crate) async fn validate_update_candidate(binary: &std::path::Path, config_path: &str) -> Result<()> {
        let command = handle::Handle::app_handle().shell().command(binary);
        let outcome = validate_with_command(command, config_path).await?;
        anyhow::ensure!(
            outcome.is_valid(),
            "MeowZ rejected the active configuration: {outcome:?}"
        );
        Ok(())
    }

    /// Skips the subprocess when these bytes were already accepted by the same core build.
    pub async fn validate_config_outcome_with(&self, yaml: &str) -> Result<ValidationOutcome> {
        if !self.try_start() {
            logging!(info, Type::Validate, "验证已在进行中，跳过新的验证请求");
            return Ok(ValidationOutcome::Busy);
        }
        let _validation = DropGuard::new((), |()| {
            self.finish();
        });
        logging!(info, Type::Validate, "生成临时配置文件用于验证");

        // The test run reads the app dir, which never sees updates made by a service core.
        crate::core::service::sync_runtime_geo_by_service().await;
        let updated = sidecar::updated_binary(allow_updated_validation_core().await);
        let fingerprint = validation_fingerprint(yaml, updated.as_deref());
        if *LAST_VALIDATED.lock() == Some(fingerprint) {
            logging!(info, Type::Validate, "配置与上次通过验证的字节一致，跳过内核检查");
            return Ok(ValidationOutcome::Valid);
        }

        let check_path = dirs::app_home_dir()?.join(crate::constants::files::CHECK_CONFIG);
        help::save_yaml_str(&check_path, yaml, None).await?;
        let outcome =
            validate_with_command(sidecar::command(updated.as_deref())?, dirs::path_to_str(&check_path)?).await?;
        if outcome.is_valid() {
            *LAST_VALIDATED.lock() = Some(fingerprint);
            let _ = fs::remove_file(&check_path).await;
        }
        Ok(outcome)
    }
}

async fn validate_with_command(command: ShellCommand, config_path: &str) -> Result<ValidationOutcome> {
    let app_dir = dirs::app_home_dir()?;
    let app_dir_str = dirs::path_to_str(&app_dir)?;
    let command = command.args(["-t", "-d", app_dir_str, "-f", config_path]);
    let mut child = spawn_validation_child(command.into())
        .with_context(|| format!("failed to run MeowZ validation for {config_path:?}"))?;
    wait_for_core_validation(&mut child, CORE_VALIDATION_TIMEOUT)
        .await
        .with_context(|| format!("MeowZ validation did not complete for {config_path:?}"))
}

fn has_ext<P: AsRef<std::path::Path>>(path: P, ext: &str) -> bool {
    path.as_ref()
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case(ext))
}

fn spawn_validation_child(command: std::process::Command) -> io::Result<Child> {
    // Keep the Tauri-resolved sidecar path and platform command flags, but own
    // the child so dropping a timed-out wait cannot leave it running.
    Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

#[derive(Default)]
struct ValidationOutput {
    head: Vec<u8>,
    tail: Vec<u8>,
    truncated: bool,
    fatal: bool,
}

impl ValidationOutput {
    async fn collect(&mut self, mut reader: impl AsyncRead + Unpin, check_fatal: bool) -> io::Result<()> {
        // Keep scanning for fatal markers even when intermediate output is omitted.
        let mut chunk = [0; 4096 + FATAL_MARKER_OVERLAP];
        let mut carry = 0;
        loop {
            let read = reader.read(&mut chunk[carry..]).await?;
            if read == 0 {
                return Ok(());
            }

            let total = carry + read;
            if check_fatal && !self.fatal {
                self.fatal = FATAL_MARKERS
                    .iter()
                    .any(|marker| chunk[..total].windows(marker.len()).any(|window| window == *marker));
            }
            self.retain(&chunk[carry..total]);
            carry = if check_fatal && !self.fatal {
                let keep = total.min(FATAL_MARKER_OVERLAP);
                chunk.copy_within(total - keep..total, 0);
                keep
            } else {
                0
            };
        }
    }

    fn retain(&mut self, bytes: &[u8]) {
        let head_len = bytes.len().min(VALIDATION_OUTPUT_HEAD - self.head.len());
        let (prefix, tail) = bytes.split_at(head_len);
        self.head.extend_from_slice(prefix);
        let excess = (self.tail.len() + tail.len()).saturating_sub(VALIDATION_OUTPUT_TAIL);
        if excess > 0 {
            self.tail.drain(..excess);
            self.truncated = true;
        }
        self.tail.extend_from_slice(tail);
    }

    fn diagnostic(&self) -> Option<std::string::String> {
        if self.truncated {
            let head = std::string::String::from_utf8_lossy(&self.head);
            let tail = std::string::String::from_utf8_lossy(&self.tail);
            if head.trim().is_empty() && tail.trim().is_empty() {
                return None;
            }
            Some(format!(
                "{}\n[intermediate output omitted]\n{}",
                head.trim_end(),
                tail.trim_start()
            ))
        } else {
            let mut full = self.head.clone();
            full.extend_from_slice(&self.tail);
            let decoded = std::string::String::from_utf8_lossy(&full);
            let trimmed = decoded.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
    }
}

async fn wait_for_core_validation(child: &mut Child, deadline: Duration) -> Result<ValidationOutcome> {
    let stdout = child.stdout.take().context("validation stdout is not piped")?;
    let stderr = child.stderr.take().context("validation stderr is not piped")?;
    let mut out = ValidationOutput::default();
    let mut err = ValidationOutput::default();
    let result = tokio::time::timeout(deadline, async {
        tokio::try_join!(child.wait(), out.collect(stdout, false), err.collect(stderr, true))
    })
    .await;
    let diagnostic = || err.diagnostic().or_else(|| out.diagnostic());

    let status = match result {
        Ok(Ok((status, (), ()))) => status,
        Ok(Err(error)) => {
            child
                .kill()
                .await
                .context("failed to reap validation core after an I/O error")?;
            return Err(error.into());
        }
        Err(_) => {
            let mut message = format!(
                "Core configuration validation timed out after {}s",
                deadline.as_secs_f64()
            );
            if let Some(detail) = diagnostic() {
                message.push_str(": ");
                message.push_str(&detail);
            }
            if let Err(error) = child.kill().await {
                let detail = format!("Failed to terminate and reap validation core: {error}");
                logging!(warn, Type::Validate, "{detail}");
                message.push_str(&format!(". {detail}"));
            }
            return Ok(ValidationOutcome::invalid(ValidationErrorKind::Timeout, message));
        }
    };

    if status.success() && !err.fatal {
        return Ok(ValidationOutcome::Valid);
    }
    let message = diagnostic().unwrap_or_else(|| {
        status.code().map_or_else(
            || "验证进程被终止，请检查是否有安全软件阻止了内核运行，或电脑 CPU/运行环境是否支持该内核程序。".to_owned(),
            |code| format!("验证进程异常退出，退出码: {code}"),
        )
    });
    Ok(if status.code().is_none() {
        ValidationOutcome::invalid(ValidationErrorKind::ProcessTerminated, message)
    } else {
        ValidationOutcome::invalid_from_message(message)
    })
}

singleton!(CoreConfigValidator, CORECONFIGVALIDATOR);

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn fixture(mode: &str) -> Result<Child> {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        let (_, module) = module_path!()
            .split_once("::")
            .context("fixture is not in a test module")?;
        command
            .args([
                "--exact",
                &format!("{module}::core_fixture"),
                "--ignored",
                "--nocapture",
            ])
            .env("MVR_VALIDATION_FIXTURE", mode);
        spawn_validation_child(command).context("spawn validation fixture")
    }

    #[test]
    #[ignore = "subprocess fixture; driven by the validation tests"]
    fn core_fixture() -> io::Result<()> {
        match std::env::var("MVR_VALIDATION_FIXTURE").as_deref() {
            Ok("hang") => std::thread::sleep(Duration::from_secs(30)),
            Ok("reject") => {
                println!("benign startup output");
                io::stderr().write_all(b"invalid route: \xff port\n")?;
                std::process::exit(3);
            }
            Ok("fatal") => {
                let mut stderr = io::stderr().lock();
                stderr.write_all(b"Parse config error\n")?;
                stderr.write_all(&vec![b'x'; 128 * 1024])?;
            }
            Ok("ok") => eprintln!("Core warning: optional setting ignored"),
            _ => return Err(io::Error::other("missing validation fixture mode")),
        }
        Ok(())
    }

    #[tokio::test]
    async fn times_out_and_reaps_the_validation_child() -> Result<()> {
        let mut child = fixture("hang")?;
        assert!(child.id().is_some());
        let result = wait_for_core_validation(&mut child, Duration::from_millis(250)).await?;
        assert!(matches!(
            result,
            ValidationOutcome::Invalid {
                kind: ValidationErrorKind::Timeout,
                ..
            }
        ));
        assert!(child.id().is_none());
        let status = child.try_wait()?.context("validation child was not reaped")?;
        assert!(!status.success());
        Ok(())
    }

    #[tokio::test]
    async fn rejection_preserves_stderr_over_stdout_and_lossy_bytes() -> Result<()> {
        let result = wait_for_core_validation(&mut fixture("reject")?, Duration::from_secs(5)).await?;
        assert_eq!(
            result,
            ValidationOutcome::invalid(ValidationErrorKind::CoreRejected, "invalid route: � port")
        );
        Ok(())
    }

    #[tokio::test]
    async fn drains_large_stderr_and_preserves_fatal_and_tail_output() -> Result<()> {
        let result = wait_for_core_validation(&mut fixture("fatal")?, Duration::from_secs(5)).await?;
        let ValidationOutcome::Invalid { message, .. } = result else {
            anyhow::bail!("expected fatal stderr to fail a successful exit");
        };
        assert!(message.starts_with("Parse config error\n"));
        assert!(message.contains("\n[intermediate output omitted]\n"));
        assert!(message.len() <= VALIDATION_OUTPUT_LIMIT + "\n[intermediate output omitted]\n".len());
        Ok(())
    }

    #[tokio::test]
    async fn detects_markers_split_across_stream_reads() {
        let (reader, mut writer) = tokio::io::duplex(2);
        let mut output = ValidationOutput::default();
        let write = async move {
            use tokio::io::AsyncWriteExt as _;
            writer.write_all(b"Parse config error").await
        };
        tokio::try_join!(output.collect(reader, true), write).unwrap();
        assert!(output.fatal);
    }

    #[tokio::test]
    async fn accepts_a_successful_core_with_nonfatal_stderr() -> Result<()> {
        let result = wait_for_core_validation(&mut fixture("ok")?, Duration::from_secs(5)).await?;
        assert_eq!(result, ValidationOutcome::Valid);
        Ok(())
    }
}
