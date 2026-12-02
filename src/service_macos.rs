use anyhow::{bail, Result};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn launch(snapshot: &Path, log: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let home = gitsync::config::default_config_path()?;
    let home = home
        .ancestors()
        .nth(3)
        .expect("default config has a home directory");
    let bundle: PathBuf = home.join("Library/Application Support/GitSync/GitSync.app");
    let contents = bundle.join("Contents");
    let executable = contents.join("MacOS/GitSyncMenu");
    let binary = include_bytes!(concat!(env!("OUT_DIR"), "/GitSyncMenu"));
    let plist = include_bytes!("../macos/Info.plist");
    let mut digest = DefaultHasher::new();
    binary.hash(&mut digest);
    plist.hash(&mut digest);
    let fingerprint = format!("{:016x}", digest.finish());
    let marker = contents.join("Resources/Build");
    if !executable.is_file() || fs::read_to_string(&marker).ok().as_deref() != Some(&fingerprint) {
        fs::create_dir_all(executable.parent().expect("bundle executable has a parent"))?;
        let mut file = tempfile::NamedTempFile::new_in(executable.parent().unwrap())?;
        std::io::Write::write_all(&mut file, binary)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        file.persist(&executable)?;
        fs::write(contents.join("Info.plist"), plist)?;
        fs::create_dir_all(marker.parent().unwrap())?;
        fs::write(&marker, &fingerprint)?;
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&bundle)
            .status()?;
        if !signed.success() {
            let _ = fs::remove_file(marker);
            bail!("Could not sign the GitSync menu app");
        }
    }
    let launched = Command::new("/usr/bin/open")
        .args(["-g", "-n", "-a"])
        .arg(bundle)
        .arg("--args")
        .arg(snapshot)
        .arg(log)
        .arg(std::process::id().to_string())
        .status()?;
    if !launched.success() {
        bail!("The macOS graphical session could not open the GitSync menu app");
    }
    Ok(())
}
