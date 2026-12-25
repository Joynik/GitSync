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

pub struct Homebrew {
    pub brew: PathBuf,
    executable: PathBuf,
    formula: PathBuf,
    linked: PathBuf,
    pending: Option<PathBuf>,
    failed: Option<PathBuf>,
}

impl Homebrew {
    pub fn detect() -> Option<Self> {
        let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
        let formula = executable.ancestors().nth(3)?;
        let cellar = formula.parent()?;
        if formula.file_name()? != "gitsync" || cellar.file_name()? != "Cellar" {
            return None;
        }
        let brew = cellar.parent()?.join("bin/brew");
        let linked = cellar.parent()?.join("opt/gitsync/bin/gitsync");
        brew.is_file().then(|| Self {
            brew,
            formula: formula.to_owned(),
            executable: executable.clone(),
            linked,
            pending: None,
            failed: None,
        })
    }

    fn replacement(&self) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let path = self.linked.canonicalize().ok()?;
        // Only follow the same formula in this Homebrew prefix.
        if path == self.executable
            || !path.ends_with("bin/gitsync")
            || path.ancestors().nth(3)? != self.formula
        {
            return None;
        }
        let metadata = path.metadata().ok()?;
        (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then_some(path)
    }

    pub fn update_ready(&mut self) -> bool {
        // Ignore transient unlink/relink operations during installation.
        let next = self.replacement();
        if self.failed != next {
            self.failed = None;
        }
        let ready = self.failed.is_none() && next.is_some() && self.pending == next;
        self.pending = next;
        ready
    }

    pub fn restart(&mut self) -> Result<()> {
        use std::os::unix::process::CommandExt;
        let Some(path) = self
            .replacement()
            .filter(|p| Some(p) == self.pending.as_ref())
        else {
            bail!("Homebrew target changed while finishing sync");
        };
        // Preserve the launchd job, PID, environment and original watch options.
        let error = Command::new(&path).args(std::env::args_os().skip(1)).exec();
        self.failed = Some(path);
        Err(error.into())
    }
}

pub fn launch(
    snapshot: &Path,
    log: &Path,
    brew: Option<&Path>,
    commands: &Path,
    config: &Path,
) -> Result<()> {
    let bundle = application_directory()?.join("GitSync.app");
    install_menu(&bundle)?;
    let launched = Command::new("/usr/bin/open")
        .args(["-g", "-n", "-a"])
        .arg(bundle)
        .arg("--args")
        .arg(snapshot)
        .arg(log)
        .arg(brew.unwrap_or_else(|| Path::new("")))
        .arg(commands)
        .arg(config)
        .status()?;
    if !launched.success() {
        bail!("The macOS graphical session could not open the GitSync menu app");
    }
    Ok(())
}

fn install_menu(bundle: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let contents = bundle.join("Contents");
    let executable = contents.join("MacOS/GitSyncMenu");
    let binary = include_bytes!(concat!(env!("OUT_DIR"), "/GitSyncMenu"));
    let plist = include_str!("../macos/Info.plist").replace("@VERSION@", env!("CARGO_PKG_VERSION"));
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
            .arg(bundle)
            .status()?;
        if !signed.success() {
            let _ = fs::remove_file(marker);
            bail!("Could not sign the GitSync menu app");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_requires_a_stable_executable_in_the_same_formula() -> Result<()> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let formula = root.join("Cellar/gitsync");
        let linked = root.join("opt");
        let mut install = Homebrew {
            brew: root.join("bin/brew"),
            executable: formula.join("1/bin/gitsync"),
            formula: formula.clone(),
            linked: linked.clone(),
            pending: None,
            failed: None,
        };
        for (target, valid) in [
            (install.executable.clone(), false),
            (root.join("Cellar/other/2/bin/gitsync"), false),
            (formula.join("2/bin/gitsync"), true),
        ] {
            fs::create_dir_all(target.parent().unwrap())?;
            fs::write(&target, "fixture")?;
            symlink(&target, &linked)?;
            assert!(!install.update_ready());
            assert!(!install.update_ready());
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
            assert!(!install.update_ready());
            assert_eq!(install.update_ready(), valid);
            fs::remove_file(&linked)?;
            assert!(!install.update_ready());
        }
        Ok(())
    }

    #[test]
    fn installed_menu_is_signed_and_matches_package_version() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bundle = dir.path().join("GitSync.app");
        install_menu(&bundle)?;
        let plist = bundle.join("Contents/Info.plist");
        for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
            let output = Command::new("/usr/bin/plutil")
                .args(["-extract", key, "raw"])
                .arg(&plist)
                .output()?;
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout)?.trim(),
                env!("CARGO_PKG_VERSION")
            );
        }
        let signature = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(bundle)
            .output()?;
        assert!(signature.status.success(), "{signature:?}");
        Ok(())
    }
}
