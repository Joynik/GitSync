use anyhow::{bail, Result};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn application_directory() -> Result<PathBuf> {
    let config = gitsync::config::default_config_path()?;
    let home = config
        .ancestors()
        .nth(3)
        .expect("default config has a home directory");
    Ok(home.join("Library/Application Support/GitSync"))
}

pub fn homebrew() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
    let formula = executable.ancestors().nth(3)?;
    let cellar = formula.parent()?;
    if formula.file_name()? != "gitsync" || cellar.file_name()? != "Cellar" {
        return None;
    }
    let brew = cellar.parent()?.join("bin/brew");
    brew.is_file().then_some(brew)
}

pub fn launch(snapshot: &Path, log: &Path, brew: Option<&Path>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let bundle = application_directory()?.join("GitSync.app");
    let contents = bundle.join("Contents");
    let executable = contents.join("MacOS/GitSyncMenu");
    let binary = include_bytes!(concat!(env!("OUT_DIR"), "/GitSyncMenu"));
    let plist = include_bytes!("../macos/Info.plist");
    let icons: &[(&str, &[u8])] = &[
        ("GitSync.png", include_bytes!("../assets/gitsync-menu.png")),
        (
            "GitSync-sync.png",
            include_bytes!("../assets/gitsync-menu-sync.png"),
        ),
        (
            "GitSync-pause.png",
            include_bytes!("../assets/gitsync-menu-pause.png"),
        ),
        (
            "GitSync-error.png",
            include_bytes!("../assets/gitsync-menu-error.png"),
        ),
        ("GitSync.icns", include_bytes!("../assets/GitSync.icns")),
    ];
    let mut digest = DefaultHasher::new();
    binary.hash(&mut digest);
    plist.hash(&mut digest);
    icons.hash(&mut digest);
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
        for (name, data) in icons {
            fs::write(contents.join("Resources").join(name), data)?;
        }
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
        .arg(brew.unwrap_or_else(|| Path::new("")))
        .status()?;
    if !launched.success() {
        bail!("The macOS graphical session could not open the GitSync menu app");
    }
    Ok(())
}
