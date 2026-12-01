//! Local storage for an already-issued Linux session proof. This API never
//! grants authorization and is not exposed to the app webview.
use crate::{OwnerCredentials, OwnerIdentity, OwnerSessionProof};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{ErrorKind, Read as _, Write as _},
    os::{
        fd::{AsRawFd as _, FromRawFd as _},
        unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

const DIRECTORY: &CStr = c".linux-service-reattach";
const PROOF: &CStr = c"proof.json";
const MAX_RECORD_BYTES: u64 = 4096;
static SERIAL: AtomicU32 = AtomicU32::new(0);

/// Sensitive: intentionally has no Debug implementation.
#[derive(Serialize, Deserialize)]
pub struct LinuxSavedSessionProof {
    identity: OwnerIdentity,
    exact_root: PathBuf,
    proof: OwnerSessionProof,
    core_sha256: String,
}

impl LinuxSavedSessionProof {
    pub fn proof(&self) -> &OwnerSessionProof {
        &self.proof
    }

    pub fn core_sha256(&self) -> &str {
        &self.core_sha256
    }
}

fn is_exact_lower_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .as_bytes()
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn open_at(dir: &File, name: &CStr, flags: i32, mode: u32) -> std::io::Result<File> {
    let fd = unsafe {
        platform_lib::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | platform_lib::O_CLOEXEC | platform_lib::O_NOFOLLOW | platform_lib::O_NONBLOCK,
            mode,
        )
    };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn private_directory(credentials: &OwnerCredentials, create: bool) -> Result<Option<(File, PathBuf, u32)>> {
    let OwnerIdentity::Unix { uid, gid } = credentials.identity else {
        anyhow::bail!("Linux session cache requires the current Unix identity");
    };
    ensure!(
        uid == unsafe { platform_lib::geteuid() } && gid == unsafe { platform_lib::getegid() },
        "session cache owner is not the current Unix identity"
    );
    let supplied = Path::new(&credentials.app_data_dir);
    let canonical = supplied.canonicalize()?;
    // Use the same canonical owner-root binding as service authentication;
    // then create/access the private record through directory descriptors.
    ensure!(canonical.is_absolute(), "session cache root must be absolute");
    let path = CString::new(canonical.as_os_str().as_bytes())?;
    let fd = unsafe {
        platform_lib::open(
            path.as_ptr(),
            platform_lib::O_RDONLY | platform_lib::O_DIRECTORY | platform_lib::O_NOFOLLOW | platform_lib::O_CLOEXEC,
        )
    };
    ensure!(fd >= 0, "could not open the authenticated app-data root");
    let root = unsafe { File::from_raw_fd(fd) };
    ensure!(
        root.metadata()?.uid() == uid,
        "session cache app-data root owner differs"
    );
    if create && unsafe { platform_lib::mkdirat(root.as_raw_fd(), DIRECTORY.as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != ErrorKind::AlreadyExists {
            return Err(error.into());
        }
    }
    let dir = match open_at(&root, DIRECTORY, platform_lib::O_RDONLY | platform_lib::O_DIRECTORY, 0) {
        Ok(dir) => dir,
        Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = dir.metadata()?;
    ensure!(
        metadata.uid() == uid && metadata.mode() & 0o7777 == 0o700,
        "session cache directory is not private"
    );
    ensure!(
        unsafe { platform_lib::flock(dir.as_raw_fd(), platform_lib::LOCK_EX | platform_lib::LOCK_NB) } == 0,
        "session cache is busy"
    );
    Ok(Some((dir, canonical, uid)))
}

fn read_private_file(dir: &File, uid: u32) -> Result<Option<LinuxSavedSessionProof>> {
    let file = match open_at(dir, PROOF, platform_lib::O_RDONLY, 0) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.mode() & 0o7777 == 0o600 && meta.nlink() == 1,
        "session proof file is not a private regular file"
    );
    let mut contents = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut contents)?;
    ensure!(
        contents.len() as u64 <= MAX_RECORD_BYTES,
        "session proof file is too large"
    );
    // Do not include deserializer detail or file data in errors.
    serde_json::from_slice(&contents)
        .map(Some)
        .map_err(|_| anyhow::anyhow!("invalid saved session proof"))
}

fn matches_owner(record: &LinuxSavedSessionProof, credentials: &OwnerCredentials, root: &Path) -> bool {
    record.identity == credentials.identity
        && record.exact_root == root
        && record.proof.generation > 0
        && is_exact_lower_hex(&record.proof.token)
        && is_exact_lower_hex(&record.core_sha256)
}

/// Read the candidate proof. It is still inert until the service verifies it.
pub fn load_linux_session_proof(credentials: &OwnerCredentials) -> Result<Option<LinuxSavedSessionProof>> {
    let Some((dir, root, uid)) = private_directory(credentials, false)? else {
        return Ok(None);
    };
    let saved = read_private_file(&dir, uid)?;
    ensure!(
        saved
            .as_ref()
            .is_none_or(|record| matches_owner(record, credentials, &root)),
        "saved session proof is not bound to the authenticated owner"
    );
    Ok(saved)
}

/// Save only a proof that was accepted by the ordinary verified service Start.
pub fn save_linux_session_proof(
    credentials: &OwnerCredentials,
    proof: &OwnerSessionProof,
    core_sha256: &str,
) -> Result<()> {
    let (dir, exact_root, uid) =
        private_directory(credentials, true)?.context("missing private session cache directory")?;
    let record = LinuxSavedSessionProof {
        identity: credentials.identity.clone(),
        exact_root,
        proof: proof.clone(),
        core_sha256: core_sha256.to_owned(),
    };
    ensure!(
        matches_owner(&record, credentials, &record.exact_root),
        "invalid owner proof to persist"
    );
    // Inspect the old entry before replacement; never follow a symlink or
    // silently convert a shared/hardlinked file into a trusted proof.
    if let Some(current) = read_private_file(&dir, uid)? {
        ensure!(
            matches_owner(&current, credentials, &record.exact_root)
                && (current.proof.generation < record.proof.generation || current.proof == record.proof),
            "saved session proof is foreign or newer than the accepted proof"
        );
    }
    let temp = CString::new(format!(
        ".proof-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))?;
    let mut file = open_at(
        &dir,
        &temp,
        platform_lib::O_WRONLY | platform_lib::O_CREAT | platform_lib::O_EXCL,
        0o600,
    )?;
    let result: Result<()> = (|| {
        let bytes = serde_json::to_vec(&record)?;
        ensure!(
            bytes.len() as u64 <= MAX_RECORD_BYTES,
            "session proof file is too large"
        );
        ensure!(
            file.metadata()?.mode() & 0o7777 == 0o600,
            "new session proof is not private"
        );
        file.write_all(&bytes)?;
        file.sync_all()?;
        ensure!(
            unsafe { platform_lib::renameat(dir.as_raw_fd(), temp.as_ptr(), dir.as_raw_fd(), PROOF.as_ptr()) } == 0,
            "atomic saved proof replacement failed"
        );
        dir.sync_all()?;
        Ok(())
    })();
    drop(file);
    if result.is_err() {
        unsafe {
            platform_lib::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0);
        }
    }
    result
}

/// On intentional authorized Stop, remove only the exact proof used to stop.
pub fn clear_linux_session_proof(credentials: &OwnerCredentials, expected: &OwnerSessionProof) -> Result<()> {
    let Some((dir, root, uid)) = private_directory(credentials, false)? else {
        return Ok(());
    };
    if read_private_file(&dir, uid)?
        .is_some_and(|record| matches_owner(&record, credentials, &root) && record.proof == *expected)
    {
        ensure!(
            unsafe { platform_lib::unlinkat(dir.as_raw_fd(), PROOF.as_ptr(), 0) } == 0,
            "could not remove the stopped session proof"
        );
        dir.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    struct Root(PathBuf);
    impl Root {
        fn new() -> Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "mvr-proof-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }

        fn credentials(&self) -> OwnerCredentials {
            OwnerCredentials {
                identity: OwnerIdentity::Unix {
                    uid: unsafe { platform_lib::geteuid() },
                    gid: unsafe { platform_lib::getegid() },
                },
                app_data_dir: self.0.to_string_lossy().into_owned(),
                token: None,
            }
        }

        fn proof_path(&self) -> PathBuf {
            self.0.join(".linux-service-reattach/proof.json")
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn proof(generation: u64, character: &str) -> OwnerSessionProof {
        OwnerSessionProof {
            generation,
            token: character.repeat(64),
        }
    }

    #[test]
    fn private_proof_rotates_and_old_stop_cannot_clear_the_new_record() -> Result<()> {
        let root = Root::new()?;
        let credentials = root.credentials();
        let first = proof(3, "1");
        let newer = proof(4, "2");
        let conflicting = proof(4, "3");
        let digest = "b".repeat(64);
        assert!(load_linux_session_proof(&credentials)?.is_none());
        save_linux_session_proof(&credentials, &first, &digest)?;
        assert_eq!(std::fs::metadata(root.proof_path())?.mode() & 0o7777, 0o600);
        save_linux_session_proof(&credentials, &newer, &digest)?;
        assert!(save_linux_session_proof(&credentials, &first, &digest).is_err());
        assert!(save_linux_session_proof(&credentials, &conflicting, &digest).is_err());
        clear_linux_session_proof(&credentials, &first)?;
        let saved = load_linux_session_proof(&credentials)?.context("proof lost")?;
        assert_eq!(saved.proof(), &newer);
        assert_eq!(saved.core_sha256(), digest);
        clear_linux_session_proof(&credentials, &newer)?;
        assert!(load_linux_session_proof(&credentials)?.is_none());
        Ok(())
    }

    #[test]
    fn unreadable_or_foreign_cache_never_preserves_an_active_proof() -> Result<()> {
        let root = Root::new()?;
        let other = Root::new()?;
        let credentials = root.credentials();
        let accepted = proof(7, "7");
        let digest = "a".repeat(64);
        save_linux_session_proof(&credentials, &accepted, &digest)?;
        std::fs::create_dir(other.proof_path().parent().expect("fixture path"))?;
        std::fs::set_permissions(
            other.proof_path().parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )?;
        std::fs::copy(root.proof_path(), other.proof_path())?;
        assert!(load_linux_session_proof(&other.credentials()).is_err());
        std::fs::set_permissions(root.proof_path(), std::fs::Permissions::from_mode(0o644))?;
        assert!(load_linux_session_proof(&credentials).is_err());
        assert!(save_linux_session_proof(&credentials, &accepted, &digest).is_err());
        std::fs::set_permissions(root.proof_path(), std::fs::Permissions::from_mode(0o600))?;
        std::fs::write(root.proof_path(), b"not a record")?;
        assert!(load_linux_session_proof(&credentials).is_err());
        Ok(())
    }

    #[test]
    fn symlink_and_hardlink_are_never_followed_or_used() -> Result<()> {
        let root = Root::new()?;
        let other = Root::new()?;
        let credentials = root.credentials();
        let accepted = proof(7, "7");
        let digest = "a".repeat(64);
        save_linux_session_proof(&credentials, &accepted, &digest)?;
        let outside = other.0.join("outside");
        std::fs::hard_link(root.proof_path(), &outside)?;
        assert!(load_linux_session_proof(&credentials).is_err());
        let contents = std::fs::read(&outside)?;
        std::fs::remove_file(root.proof_path())?;
        symlink(&outside, root.proof_path())?;
        assert!(load_linux_session_proof(&credentials).is_err());
        assert!(save_linux_session_proof(&credentials, &accepted, &digest).is_err());
        assert_eq!(std::fs::read(&outside)?, contents);
        Ok(())
    }
}
