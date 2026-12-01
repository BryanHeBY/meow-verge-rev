//! Linux package update races must not turn an approved hash into a pathname check.
#[cfg(target_os = "linux")]
use crate::ServiceErrorCode;
use crate::core::auth::ServiceError;
#[cfg(target_os = "linux")]
use crate::core::trusted_core_location::require_trusted_core_location;
use crate::core::trusted_core_location::untrusted;
#[cfg(target_os = "linux")]
use sha2::{Digest as _, Sha256};
#[cfg(target_os = "linux")]
use std::{
    fs::{File, OpenOptions},
    io::{self, Read as _, Seek as _},
    os::fd::AsRawFd as _,
    os::unix::{
        fs::{MetadataExt as _, OpenOptionsExt as _},
        process::CommandExt as _,
    },
    path::{Path, PathBuf},
    process::Command,
};

/// The owned FD stays alive until Command::spawn has completed. The kernel
/// resolves procfs to the already-open ELF, even if the package file is renamed.
#[derive(Debug)]
pub(crate) struct HeldCore {
    #[cfg(target_os = "linux")]
    file: File,
    #[cfg(target_os = "linux")]
    launch_name: PathBuf,
    #[cfg(target_os = "linux")]
    sha256: String,
}

#[cfg(target_os = "linux")]
impl HeldCore {
    pub(super) fn verified(path: &Path, expected: &str) -> Result<Self, ServiceError> {
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(untrusted("invalid SHA-256 for the requested service core"));
        }
        require_trusted_core_location(path)?;
        let file = open_elf(path, !cfg!(feature = "test"))
            .map_err(|error| untrusted(format!("failed to open approved ELF {path:?}: {error}")))?;
        let mut file = file;
        let mut sha256 = Sha256::new();
        let mut bytes = [0_u8; 65536];
        loop {
            let length = file
                .read(&mut bytes)
                .map_err(|error| untrusted(format!("failed to hash approved ELF {path:?}: {error}")))?;
            if length == 0 {
                break;
            }
            sha256.update(&bytes[..length]);
        }
        let actual = sha256.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>();
        if actual != expected.to_ascii_lowercase() {
            return Err(ServiceError::new(
                ServiceErrorCode::CoreDigestMismatch,
                "The approved Meow service core differs from the current package. Reinstall Meow Verge Service.",
            ));
        }
        Ok(Self {
            file,
            launch_name: path.to_owned(),
            sha256: actual,
        })
    }

    /// Package build provenance is independent of a client-provided hash.
    /// Until a native-qualified package stamps its digest, do not pass the
    /// optional private descriptor. Matching versions or pathnames are not evidence.
    pub(super) fn scoped_tun_off_package_is_qualified() -> bool {
        Self::qualified_scoped_digest().is_some()
    }

    fn qualified_scoped_digest() -> Option<&'static str> {
        option_env!("MVR_QUALIFIED_SCOPED_TUN_CORE_SHA256")
            .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
    }

    pub(super) fn qualifies_scoped_tun_off(&self) -> bool {
        self.matches_scoped_package_digest(Self::qualified_scoped_digest())
    }

    fn matches_scoped_package_digest(&self, qualified: Option<&str>) -> bool {
        qualified.is_some_and(|digest| {
            digest.len() == 64
                && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                && self.sha256.eq_ignore_ascii_case(digest)
        })
    }

    pub(super) fn confirm_pid(&self, pid: u32) -> io::Result<()> {
        let held = self.file.metadata()?;
        let actual = std::fs::metadata(format!("/proc/{pid}/exe"))?;
        if !actual.is_file() || (actual.dev(), actual.ino()) != (held.dev(), held.ino()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "spawned service core did not use the verified executable",
            ));
        }
        Ok(())
    }

    /// No fallback to the original pathname is permitted on spawn failure.
    /// Preserve argv[0] even though the actual exec filename is the held FD.
    pub(super) fn command(&self) -> Command {
        let mut command = Command::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        command.arg0(&self.launch_name);
        command
    }
}

#[cfg(target_os = "linux")]
fn open_elf(path: &Path, require_root: bool) -> io::Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(platform_lib::O_NOFOLLOW | platform_lib::O_CLOEXEC | platform_lib::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.mode() & 0o111 == 0
        || (require_root && (metadata.uid() != 0 || metadata.mode() & 0o7022 != 0))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a trusted regular executable",
        ));
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if magic != *b"\x7fELF" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not an ELF executable"));
    }
    file.rewind()?;
    Ok(file)
}

pub(crate) async fn prepare(config: &crate::CoreConfig) -> Result<Option<HeldCore>, ServiceError> {
    let Some(expected) = config.expected_core_sha256.clone() else {
        return Ok(None);
    };
    #[cfg(target_os = "linux")]
    {
        let path = config.core_path.clone();
        tokio::task::spawn_blocking(move || {
            let approved = super::runtime_generation::validate_core_path(&path)?;
            if !cfg!(feature = "test") {
                let package = Path::new(crate::linux_package::CORE);
                if approved.executable().file_name() != package.file_name() {
                    return Err(untrusted("verified launch requires the packaged Meow executable name"));
                }
                // The client's assertion is also compared with the trusted
                // package, so an obsolete approved copy cannot attest itself.
                HeldCore::verified(package, &expected)?;
            }
            HeldCore::verified(approved.executable(), &expected).map(Some)
        })
        .await
        .map_err(|error| untrusted(format!("core identity check did not finish: {error}")))?
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = expected;
        Err(untrusted("verified core launch is only supported on Linux"))
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn executes_the_checked_inode_when_the_approved_name_is_replaced() -> anyhow::Result<()> {
    use std::{fs, time::SystemTime};

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let moment = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_nanos();
    let root = std::env::temp_dir().join(format!("mvr-held-core-{}-{moment}", std::process::id()));
    fs::create_dir(&root)?;
    let root = Scratch(root);
    let approved = root.0.join("verge-meow");
    let replacement = root.0.join("replacement");
    fs::copy("/bin/sleep", &approved)?;
    fs::copy("/bin/false", &replacement)?;
    let held = HeldCore {
        file: open_elf(&approved, false)?,
        launch_name: approved.clone(),
        sha256: "ba".repeat(32),
    };
    assert!(!held.matches_scoped_package_digest(None));
    assert!(!held.matches_scoped_package_digest(Some(&"aa".repeat(32))));
    assert!(!held.matches_scoped_package_digest(Some(&"gz".repeat(32))));
    assert!(held.matches_scoped_package_digest(Some(&"BA".repeat(32))));
    let alias = root.0.join("alias");
    std::os::unix::fs::symlink(&approved, &alias)?;
    assert!(open_elf(&alias, false).is_err());
    fs::rename(replacement, approved)?;
    let child = Child(held.command().arg("20").spawn()?);
    held.confirm_pid(child.0.id())?;
    let identity =
        super::process::process_identity(child.0.id())?.ok_or_else(|| anyhow::anyhow!("expected a live held child"))?;
    let entity = held.file.metadata()?;
    assert_eq!(identity.executable_inode, Some((entity.dev(), entity.ino())));
    assert_ne!(fs::metadata(&held.launch_name)?.ino(), entity.ino());
    Ok(())
}
