//! Trust boundary between the unprivileged UI and the packaged Linux helpers.
use std::{os::unix::fs::MetadataExt as _, path::Path};

pub const APP: &str = "/usr/bin/meow-verge-rev";
pub const CORE: &str = "/usr/bin/verge-meow";
pub const SERVICE: &str = "/usr/bin/meow-verge-service";
pub const INSTALLER: &str = "/usr/bin/meow-verge-service-install";
pub const UNINSTALLER: &str = "/usr/bin/meow-verge-service-uninstall";

fn trusted(path: &Path, executable: bool) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.uid() == 0
            && meta.mode() & 0o7022 == 0
            && if executable {
                meta.is_file() && meta.mode() & 0o111 == 0o111
            } else {
                meta.is_dir()
            }
    })
}

pub fn binaries_are_trusted() -> bool {
    Path::new("/usr/bin").ancestors().all(|dir| trusted(dir, false))
        && [APP, CORE, SERVICE, INSTALLER, UNINSTALLER]
            .into_iter()
            .all(|name| trusted(Path::new(name), true))
}
